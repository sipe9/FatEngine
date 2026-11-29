//! Game executable command line.

use std::fmt;
use std::path::PathBuf;

/// Command-line usage text.
pub const USAGE: &str = "\
Usage: <game> [options]

Options:
  --frames <N>        Number of simulation ticks to run before exiting (default 60).
                      M0 runs headless; an interactive window arrives in M1.
  --project <DIR>     Project source directory (editor builds only; default: the
                      directory the game crate was built from).
  --log <FILTER>      Log filter, e.g. 'info' or 'fe_game=debug' (overrides FE_LOG).
  -h, --help          Show this help.";

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchArgs {
    pub frames: u64,
    pub project_dir: Option<PathBuf>,
    pub log_filter: Option<String>,
    pub help: bool,
}

impl Default for LaunchArgs {
    fn default() -> Self {
        LaunchArgs {
            frames: 60,
            project_dir: None,
            log_filter: None,
            help: false,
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
            "--frames" => {
                let value = value_for("--frames")?;
                parsed.frames = value.parse().map_err(|_| ArgError::InvalidValue {
                    flag: "--frames".to_owned(),
                    value,
                })?;
            }
            "--project" => parsed.project_dir = Some(PathBuf::from(value_for("--project")?)),
            "--log" => parsed.log_filter = Some(value_for("--log")?),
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
    fn defaults() {
        assert_eq!(parse_strs(&[]), Ok(LaunchArgs::default()));
    }

    #[test]
    fn all_options() {
        let args = parse_strs(&[
            "--frames",
            "10",
            "--project",
            "C:/p",
            "--log",
            "debug",
            "-h",
        ])
        .expect("valid");
        assert_eq!(args.frames, 10);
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
        assert_eq!(
            parse_strs(&["--frames", "x"]),
            Err(ArgError::InvalidValue {
                flag: "--frames".to_owned(),
                value: "x".to_owned()
            })
        );
        assert_eq!(
            parse_strs(&["--bogus"]),
            Err(ArgError::Unknown("--bogus".to_owned()))
        );
    }
}
