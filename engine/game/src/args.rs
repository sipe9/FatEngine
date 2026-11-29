//! Game executable command line.

use std::fmt;
use std::path::PathBuf;

use fe_platform::WindowMode;

/// Command-line usage text.
pub const USAGE: &str = "\
Usage: <game> [options]

Options:
  --frames <N>          Exit after N simulation ticks (default: run until closed).
  --window <MODE>       windowed (default), borderless or hidden.
  --headless            No OS window at all; runs unpaced (tests, CI, servers).
  --width <PX>          Client width for windowed/hidden (default 1280).
  --height <PX>         Client height for windowed/hidden (default 720).
  --project <DIR>       Project source directory (editor builds only; default: the
                        directory the game crate was built from).
  --log <FILTER>        Log filter, e.g. 'info' or 'fe_game=debug' (overrides FE_LOG).
  --screenshot-on-exit <PNG>
                        Save the last presented frame (automation builds only).
  -h, --help            Show this help.";

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchArgs {
    /// Stop after this many ticks; `None` = run until a quit is requested.
    pub frames: Option<u64>,
    pub window: WindowMode,
    pub headless: bool,
    pub width: u32,
    pub height: u32,
    pub project_dir: Option<PathBuf>,
    pub log_filter: Option<String>,
    pub screenshot_on_exit: Option<PathBuf>,
    pub help: bool,
}

impl Default for LaunchArgs {
    fn default() -> Self {
        LaunchArgs {
            frames: None,
            window: WindowMode::Windowed,
            headless: false,
            width: 1280,
            height: 720,
            project_dir: None,
            log_filter: None,
            screenshot_on_exit: None,
            help: false,
        }
    }
}

impl LaunchArgs {
    /// Headless arguments for tests: no window, a fixed number of ticks.
    pub fn headless_ticks(frames: u64) -> LaunchArgs {
        LaunchArgs {
            frames: Some(frames),
            headless: true,
            ..LaunchArgs::default()
        }
    }
}

/// Invalid command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgError {
    MissingValue(String),
    InvalidValue { flag: String, value: String },
    Unknown(String),
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgError::MissingValue(flag) => write!(f, "missing value for {flag}"),
            ArgError::InvalidValue { flag, value } => {
                write!(f, "invalid value '{value}' for {flag}")
            }
            ArgError::Unknown(arg) => write!(f, "unknown argument '{arg}'"),
        }
    }
}

impl std::error::Error for ArgError {}

fn number<T: std::str::FromStr>(flag: &str, value: String) -> Result<T, ArgError> {
    value.parse().map_err(|_| ArgError::InvalidValue {
        flag: flag.to_owned(),
        value,
    })
}

/// Parses arguments (without the program name).
pub fn parse<I>(args: I) -> Result<LaunchArgs, ArgError>
where
    I: IntoIterator<Item = String>,
{
    let mut parsed = LaunchArgs::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value_for = |flag: &str| {
            args.next()
                .ok_or_else(|| ArgError::MissingValue(flag.to_owned()))
        };
        match arg.as_str() {
            "--frames" => parsed.frames = Some(number("--frames", value_for("--frames")?)?),
            "--window" => {
                let value = value_for("--window")?;
                parsed.window =
                    WindowMode::parse(&value).ok_or_else(|| ArgError::InvalidValue {
                        flag: "--window".to_owned(),
                        value,
                    })?;
            }
            "--headless" => parsed.headless = true,
            "--width" => parsed.width = number("--width", value_for("--width")?)?,
            "--height" => parsed.height = number("--height", value_for("--height")?)?,
            "--project" => parsed.project_dir = Some(PathBuf::from(value_for("--project")?)),
            "--log" => parsed.log_filter = Some(value_for("--log")?),
            "--screenshot-on-exit" => {
                parsed.screenshot_on_exit = Some(PathBuf::from(value_for("--screenshot-on-exit")?));
            }
            "-h" | "--help" => parsed.help = true,
            _ => return Err(ArgError::Unknown(arg)),
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<LaunchArgs, ArgError> {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn defaults_run_interactively_in_a_window() {
        let args = parse_strs(&[]).expect("valid");
        assert_eq!(args, LaunchArgs::default());
        assert_eq!(args.frames, None);
        assert_eq!(args.window, WindowMode::Windowed);
        assert!(!args.headless);
    }

    #[test]
    fn all_options() {
        let args = parse_strs(&[
            "--frames",
            "10",
            "--window",
            "hidden",
            "--headless",
            "--width",
            "640",
            "--height",
            "360",
            "--project",
            "C:/p",
            "--log",
            "debug",
            "-h",
        ])
        .expect("valid");
        assert_eq!(args.frames, Some(10));
        assert_eq!(args.window, WindowMode::Hidden);
        assert!(args.headless);
        assert_eq!((args.width, args.height), (640, 360));
        assert_eq!(args.project_dir, Some(PathBuf::from("C:/p")));
        assert_eq!(args.log_filter.as_deref(), Some("debug"));
        assert!(args.help);
    }

    #[test]
    fn errors() {
        assert_eq!(
            parse_strs(&["--frames"]),
            Err(ArgError::MissingValue("--frames".to_owned()))
        );
        assert!(matches!(
            parse_strs(&["--frames", "x"]),
            Err(ArgError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_strs(&["--window", "fullscreen"]),
            Err(ArgError::InvalidValue { .. })
        ));
        assert_eq!(
            parse_strs(&["--bogus"]),
            Err(ArgError::Unknown("--bogus".to_owned()))
        );
    }
}
