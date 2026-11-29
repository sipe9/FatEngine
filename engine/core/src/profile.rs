//! CPU profiling with Tracy (D-017).
//!
//! All macros compile to nothing unless `fe_core` is built with the `profiling` feature (game
//! crates forward it: `fe build --profiling`). With the feature, zones are recorded only while a
//! Tracy viewer is connected (`ondemand`), and the client listens on localhost only.
//!
//! ```ignore
//! fn update() {
//!     fe_core::profile_scope!("update");
//!     fe_core::profile_scope!("cook asset", name); // with dynamic text
//! }
//! fe_core::profile::frame_mark();
//! fe_core::profile_plot!("ticks per frame", ticks as f64);
//! ```

#[cfg(feature = "profiling")]
pub use tracy_client;

/// Whether this build records profiling zones.
pub const ENABLED: bool = cfg!(feature = "profiling");

/// Starts the profiler client (no-op without the `profiling` feature). Call once, early.
pub fn init() -> bool {
    #[cfg(feature = "profiling")]
    {
        let _ = tracy_client::Client::start();
        true
    }
    #[cfg(not(feature = "profiling"))]
    {
        false
    }
}

/// Marks the end of a frame (no-op without the feature or a running client).
pub fn frame_mark() {
    #[cfg(feature = "profiling")]
    if let Some(client) = tracy_client::Client::running() {
        client.frame_mark();
    }
}

/// Names the current thread in the profiler.
pub fn set_thread_name(_name: &str) {
    #[cfg(feature = "profiling")]
    if let Some(client) = tracy_client::Client::running() {
        client.set_thread_name(_name);
    }
}

/// A profiling zone for the rest of the enclosing block. Optional second argument: dynamic text
/// attached to the zone (e.g. an asset name).
#[cfg(feature = "profiling")]
#[macro_export]
macro_rules! profile_scope {
    ($name:literal) => {
        let _fe_profile_zone = $crate::profile::tracy_client::Client::running()
            .map(|c| c.span($crate::profile::tracy_client::span_location!($name), 0));
    };
    ($name:literal, $text:expr) => {
        let _fe_profile_zone = $crate::profile::tracy_client::Client::running().map(|c| {
            let zone = c.span($crate::profile::tracy_client::span_location!($name), 0);
            zone.emit_text(::core::convert::AsRef::<str>::as_ref(&$text));
            zone
        });
    };
}

/// A profiling zone for the rest of the enclosing block (disabled build: nothing).
#[cfg(not(feature = "profiling"))]
#[macro_export]
macro_rules! profile_scope {
    ($name:literal) => {};
    ($name:literal, $text:expr) => {
        let _ = &$text;
    };
}

/// Plots a value over time in the profiler.
#[cfg(feature = "profiling")]
#[macro_export]
macro_rules! profile_plot {
    ($name:literal, $value:expr) => {
        if let Some(client) = $crate::profile::tracy_client::Client::running() {
            client.plot($crate::profile::tracy_client::plot_name!($name), $value);
        }
    };
}

/// Plots a value over time in the profiler (disabled build: nothing).
#[cfg(not(feature = "profiling"))]
#[macro_export]
macro_rules! profile_plot {
    ($name:literal, $value:expr) => {
        let _ = $value;
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn macros_are_safe_without_a_running_client() {
        // No `init()` here: tests must not open a profiler socket.
        crate::profile_scope!("test zone");
        crate::profile_scope!("test zone with text", String::from("asset"));
        crate::profile_plot!("test plot", 1.0);
        super::frame_mark();
        super::set_thread_name("test");
    }
}
