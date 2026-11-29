//! Logging setup (`tracing` facade): console sink plus an in-memory ring buffer of recent lines
//! (read by automation/agents through `recent`).
//!
//! Filter precedence: explicit override (`--log`) > `FE_LOG` environment variable > build default.
//! Builds without dev tools or automation (shipping) default to errors only.

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::sync::{Mutex, OnceLock, PoisonError};

use tracing::{Level, Metadata};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::build_info::BUILD;

/// Lines kept in the ring buffer.
const BUFFER_LINES: usize = 2000;

/// One captured log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: Level,
    pub text: String,
}

fn buffer() -> &'static Mutex<VecDeque<LogLine>> {
    static BUFFER: OnceLock<Mutex<VecDeque<LogLine>>> = OnceLock::new();
    BUFFER.get_or_init(|| Mutex::new(VecDeque::with_capacity(BUFFER_LINES)))
}

/// The most recent `max` lines at `min_level` or more severe, oldest first.
pub fn recent(max: usize, min_level: Level) -> Vec<LogLine> {
    let lines = buffer().lock().unwrap_or_else(PoisonError::into_inner);
    let mut out: Vec<LogLine> = lines
        .iter()
        .rev()
        .filter(|l| l.level <= min_level)
        .take(max)
        .cloned()
        .collect();
    out.reverse();
    out
}

/// Writer that collects one formatted event and appends it to the ring buffer on drop.
struct BufferWriter {
    level: Level,
    bytes: Vec<u8>,
}

impl Write for BufferWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for BufferWriter {
    fn drop(&mut self) {
        let text = String::from_utf8_lossy(&self.bytes);
        let mut lines = buffer().lock().unwrap_or_else(PoisonError::into_inner);
        for line in text.lines().filter(|l| !l.is_empty()) {
            if lines.len() == BUFFER_LINES {
                lines.pop_front();
            }
            lines.push_back(LogLine {
                level: self.level,
                text: line.to_owned(),
            });
        }
    }
}

struct BufferMakeWriter;

impl<'a> MakeWriter<'a> for BufferMakeWriter {
    type Writer = BufferWriter;

    fn make_writer(&'a self) -> BufferWriter {
        BufferWriter {
            level: Level::INFO,
            bytes: Vec::new(),
        }
    }

    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> BufferWriter {
        BufferWriter {
            level: *meta.level(),
            bytes: Vec::new(),
        }
    }
}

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

    let console = tracing_subscriber::fmt::layer()
        .with_ansi(io::stdout().is_terminal())
        .with_target(true);
    let ring = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(true)
        .with_writer(BufferMakeWriter);
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(console)
        .with(ring)
        .try_init();

    if let Some(spec) = &rejected {
        tracing::warn!(filter = %spec, "invalid log filter, using build default");
    }
    rejected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_keeps_recent_lines_by_level() {
        init(Some("info"));
        tracing::info!("ring buffer test info");
        tracing::warn!("ring buffer test warning");
        let all = recent(BUFFER_LINES, Level::TRACE);
        assert!(all.iter().any(|l| l.text.contains("ring buffer test info")));
        let warnings = recent(BUFFER_LINES, Level::WARN);
        assert!(
            warnings
                .iter()
                .any(|l| l.text.contains("ring buffer test warning"))
        );
        assert!(
            !warnings
                .iter()
                .any(|l| l.text.contains("ring buffer test info"))
        );
    }
}
