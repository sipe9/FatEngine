//! `fe-ref`: renders a built-in scene with the CPU reference path tracer.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use fe_ref::{Contributions, PixelFilter, RenderSettings, Strategy, render, scenes};

const USAGE: &str = "\
Usage:
  fe-ref render <SCENE> --out <FILE.exr> [--variance <FILE.exr>] [--png <FILE.png> [--ev <EV>]]
                [--width <N>] [--height <N>]
                [--spp <N>] [--seed <N>] [--max-depth <N>] [--strategy mis|light|bsdf]
                [--terms all|emitted,direct,indirect] [--filter box|center] [--threads <N>]
  fe-ref scenes

render  Path-trace a built-in scene into a linear HDR EXR (FLOAT RGBA) of the per-pixel mean;
        --variance also writes the variance of each pixel's mean; --png a clamped sRGB
        preview at exposure 2^EV (default 0). Defaults: 256 x 256,
        256 samples, seed 1, depth 32, MIS, all terms, box filter, one thread per core.
scenes  List the built-in scenes.";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("fe-ref: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn number<T: std::str::FromStr>(name: &str, text: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("invalid {name} '{text}'"))
}

fn run(args: Vec<String>) -> Result<ExitCode, String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or("missing command")?;
    match command.as_str() {
        "-h" | "--help" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        "scenes" => {
            for name in scenes::NAMES {
                println!("{name}");
            }
            Ok(ExitCode::SUCCESS)
        }
        "render" => {
            let name = args.next().ok_or("missing scene name")?;
            let setup = scenes::by_name(&name)
                .ok_or_else(|| format!("unknown scene '{name}' (fe-ref scenes lists them)"))?;
            let mut settings = RenderSettings {
                width: 256,
                height: 256,
                samples: 256,
                ..RenderSettings::default()
            };
            let mut out: Option<PathBuf> = None;
            let mut variance: Option<PathBuf> = None;
            let mut png: Option<PathBuf> = None;
            let mut ev = 0.0f64;
            while let Some(arg) = args.next() {
                let mut value = || args.next().ok_or(format!("missing value for {arg}"));
                match arg.as_str() {
                    "--out" => out = Some(PathBuf::from(value()?)),
                    "--variance" => variance = Some(PathBuf::from(value()?)),
                    "--png" => png = Some(PathBuf::from(value()?)),
                    "--ev" => ev = number("--ev", &value()?)?,
                    "--width" => settings.width = number("--width", &value()?)?,
                    "--height" => settings.height = number("--height", &value()?)?,
                    "--spp" => settings.samples = number("--spp", &value()?)?,
                    "--seed" => settings.seed = number("--seed", &value()?)?,
                    "--max-depth" => settings.max_depth = number("--max-depth", &value()?)?,
                    "--threads" => settings.threads = number("--threads", &value()?)?,
                    "--strategy" => {
                        settings.strategy = match value()?.as_str() {
                            "mis" => Strategy::Mis,
                            "light" => Strategy::LightOnly,
                            "bsdf" => Strategy::BsdfOnly,
                            other => return Err(format!("unknown strategy '{other}'")),
                        };
                    }
                    "--filter" => {
                        settings.filter = match value()?.as_str() {
                            "box" => PixelFilter::Box,
                            "center" => PixelFilter::Center,
                            other => return Err(format!("unknown filter '{other}'")),
                        };
                    }
                    "--terms" => {
                        let text = value()?;
                        settings.contributions = if text == "all" {
                            Contributions::ALL
                        } else {
                            let mut c = Contributions {
                                emitted: false,
                                direct: false,
                                indirect: false,
                            };
                            for term in text.split(',') {
                                match term {
                                    "emitted" => c.emitted = true,
                                    "direct" => c.direct = true,
                                    "indirect" => c.indirect = true,
                                    other => return Err(format!("unknown term '{other}'")),
                                }
                            }
                            c
                        };
                    }
                    _ => return Err(format!("unknown argument '{arg}'")),
                }
            }
            let out = out.ok_or("--out is required")?;
            let start = Instant::now();
            let image = render(&setup.scene, &setup.camera, &settings);
            let seconds = start.elapsed().as_secs_f64();
            image
                .save_exr(&out)
                .map_err(|e| format!("{}: {e}", out.display()))?;
            if let Some(path) = &variance {
                image
                    .save_variance_exr(path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            if let Some(path) = &png {
                image
                    .preview(ev)
                    .save_png(path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
            }
            let (mean, error) = image.average();
            let paths = f64::from(settings.width)
                * f64::from(settings.height)
                * f64::from(settings.samples);
            println!(
                "{name}: {}x{} at {} spp in {seconds:.2} s ({:.2} M paths/s); mean radiance \
                 [{:.5}, {:.5}, {:.5}] +- [{:.5}, {:.5}, {:.5}]; {} invalid samples",
                settings.width,
                settings.height,
                settings.samples,
                paths / seconds / 1e6,
                mean.x,
                mean.y,
                mean.z,
                error.x,
                error.y,
                error.z,
                image.invalid_samples
            );
            println!("wrote {}", out.display());
            Ok(if image.invalid_samples == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        _ => Err(format!("unknown command '{command}'")),
    }
}
