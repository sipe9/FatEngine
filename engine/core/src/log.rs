//! Logging setup (`tracing` facade, console sink for now).
//!
//! Filter precedence: explicit override (`--log`) > `FE_LOG` environment variable > build default.
//! Builds without dev tools or automation (shipping) default to errors only.

use std::io::IsTerminal;

use tracing_subscriber::EnvFilter;

use crate::build_info::BUILD;

/// Default log filter for this build.
pub fn default_filter() -> &'static str {
    if BUILD.dev_tools || BUILD.automation {
        "info"
    } else {
        "error"
    }
}

/// Installs the global logger. Safe to call more than once (later calls are ignored).
///
/// Returns the filter string that could not be parsed, if any (the default is used instead).
pub fn init(filter_override: Option<&str>) -> Option<String> {
    let requested = filter_override
        .map(str::to_owned)
        .or_else(|| std::env::var("FE_LOG").ok());

    let (filter, rejected) = match requested {
        Some(spec) => match EnvFilter::try_new(&spec) {
            Ok(filter) => (filter, None),
            Err(_) => (EnvFilter::new(default_filter()), Some(spec)),
        },
        None => (EnvFilter::new(default_filter()), None),
    };

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal())
        .with_target(true)
        .try_init();

    if let Some(spec) = &rejected {
        tracing::warn!(filter = %spec, "invalid log filter, using build default");
    }
    rejected
}
