//! The command line.

use std::path::{Path, PathBuf};

pub const USAGE: &str = "\
usage: fe-editor [--project DIR] [--ui-url URL | --ui-dir DIR] [--width PX] [--height PX]
                 [--gpu auto|warp|none|N] [--auto REPORT]

  --project DIR   the project to edit (default: the repository's projects/SampleGame)
  --ui-url URL    load the UI from a dev server (`npm run dev` in editor/ui: hot reload)
  --ui-dir DIR    load the UI's build from DIR (default: the repository's editor/ui/dist)
  --width PX, --height PX
                  the window's size (default 1600 x 1000)
  --gpu GPU       what the viewports render on: auto (default, or FE_GPU), warp, an adapter
                  index, or none (no viewports)
  --auto REPORT   drive the UI through the smoke scenario on a copy of the project's
                  content, write a JSON report and exit (0: passed)";

/// Where the UI comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum Ui {
    /// A Vite build, served from a virtual host.
    Dir(PathBuf),
    /// A dev server.
    Url(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub project: PathBuf,
    pub ui: Ui,
    pub width: i32,
    pub height: i32,
    /// `--gpu`, as given (the host parses it); `None`: `FE_GPU`, else auto.
    pub gpu: Option<String>,
    pub auto: Option<PathBuf>,
}

impl Args {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut out = Args {
            project: repo.join("projects/SampleGame"),
            ui: Ui::Dir(repo.join("editor/ui/dist")),
            width: 1600,
            height: 1000,
            gpu: None,
            auto: None,
        };
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            let mut value = || it.next().ok_or_else(|| format!("{a} needs a value"));
            match a.as_str() {
                "--project" => out.project = PathBuf::from(value()?),
                "--ui-url" => out.ui = Ui::Url(value()?),
                "--ui-dir" => out.ui = Ui::Dir(PathBuf::from(value()?)),
                "--width" => out.width = pixels(&a, &value()?)?,
                "--height" => out.height = pixels(&a, &value()?)?,
                "--gpu" => out.gpu = Some(value()?),
                "--auto" => out.auto = Some(PathBuf::from(value()?)),
                "-h" | "--help" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(out)
    }
}

fn pixels(arg: &str, text: &str) -> Result<i32, String> {
    match text.parse::<i32>() {
        Ok(px) if (320..=16384).contains(&px) => Ok(px),
        _ => Err(format!(
            "{arg}: a size in pixels (320 to 16384), not {text}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        Args::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn defaults_and_flags() {
        let a = parse(&[]).unwrap();
        assert!(a.project.ends_with("projects/SampleGame"));
        assert!(matches!(&a.ui, Ui::Dir(d) if d.ends_with("editor/ui/dist")));
        assert_eq!((a.width, a.height, a.auto), (1600, 1000, None));
        let a = parse(&[
            "--project",
            "P",
            "--ui-url",
            "http://localhost:5173",
            "--width",
            "800",
            "--auto",
            "r.json",
            "--gpu",
            "warp",
        ])
        .unwrap();
        assert_eq!(a.project, PathBuf::from("P"));
        assert_eq!(a.ui, Ui::Url("http://localhost:5173".into()));
        assert_eq!(a.width, 800);
        assert_eq!(a.auto, Some(PathBuf::from("r.json")));
        assert_eq!(a.gpu.as_deref(), Some("warp"));
        assert!(parse(&["--width", "12"]).is_err());
        assert!(parse(&["--project"]).is_err());
        assert!(parse(&["--fly"]).is_err());
    }
}
