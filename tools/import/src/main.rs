//! `fe-import`: imports source files into a project's content. Usually run through `fe import`.

use std::path::PathBuf;
use std::process::ExitCode;

use fe_import::settings::SettingsOverrides;
use fe_import::{GuidSource, ImportReport, ImportRequest, ReimportOutcome};

const USAGE: &str = "\
Usage:
  fe-import import [<SOURCE>] --project <DIR> --as <NAME> [--up <AXIS>] [--forward <AXIS>]
                   [--scale <M>] [--normals import|generate] [--discover-textures on|off]
                   [--texture [<MATERIAL>:]<SLOT>=<FILE>]... [--virtual-geometry on|off]
                   [--virtual-texture on|off]
                   [--reset-materials] [--dry-run]
  fe-import reimport --project <DIR> [<NAME>...] [--force]
  fe-import list --project <DIR>

import    Import SOURCE (.obj, .gltf, .glb, .fbx, .usd, .usda, .usdc, .usdz, .png, .jpg,
          .tga) as Content/<NAME>: the main asset is Content/<NAME>.fscene (.ftex for an
          image), the rest under Content/<NAME>/, and Content/<NAME>.fimport records the
          source, the settings and every GUID.
          Importing again (SOURCE may be left out) keeps the GUIDs, the settings, material
          files (unless --reset-materials) and texture settings. Options change the stored
          settings: --up/--forward are the source's axes (+x -x +y -y +z -z; they become +Y
          and -Z), --scale is metres per source unit, --texture binds a file (relative to
          the source) to a slot (base_color normal metallic_roughness roughness metallic
          occlusion emissive specular height) of one material or all, and
          --virtual-geometry marks the meshes for virtual geometry (cooked into a cluster-LOD
          DAG; their regular streams hold a proxy mesh), and --virtual-texture makes the
          textures that can be (square powers of two, 256 or more) virtual textures.
reimport  Reimport every record (or the named ones) whose source files or importer changed;
          --force reimports them all.
list      List the import records.";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("fe-import: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[derive(Default)]
struct Options {
    project: Option<PathBuf>,
    name: Option<String>,
    positional: Vec<String>,
    overrides: SettingsOverrides,
    reset_materials: bool,
    dry_run: bool,
    force: bool,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut opts = Options::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("missing value for {arg}"));
        match arg.as_str() {
            "--project" => opts.project = Some(PathBuf::from(value()?)),
            "--as" => opts.name = Some(value()?.replace('\\', "/")),
            "--up" => opts.overrides.up = Some(value()?.parse()?),
            "--forward" => opts.overrides.forward = Some(value()?.parse()?),
            "--scale" => {
                let text = value()?;
                opts.overrides.scale = Some(
                    text.parse()
                        .map_err(|_| format!("invalid --scale '{text}'"))?,
                );
            }
            "--normals" => opts.overrides.normals = Some(value()?.parse()?),
            "--discover-textures" => {
                opts.overrides.discover_textures = Some(match value()?.as_str() {
                    "on" => true,
                    "off" => false,
                    other => {
                        return Err(format!("--discover-textures is on or off, not '{other}'"));
                    }
                });
            }
            "--virtual-texture" => {
                opts.overrides.virtual_textures = Some(match value()?.as_str() {
                    "on" => true,
                    "off" => false,
                    other => {
                        return Err(format!("--virtual-texture is on or off, not '{other}'"));
                    }
                });
            }
            "--virtual-geometry" => {
                opts.overrides.virtual_geometry = Some(match value()?.as_str() {
                    "on" => true,
                    "off" => false,
                    other => {
                        return Err(format!("--virtual-geometry is on or off, not '{other}'"));
                    }
                });
            }
            "--texture" => opts
                .overrides
                .textures
                .push(SettingsOverrides::parse_texture(&value()?)?),
            "--reset-materials" => opts.reset_materials = true,
            "--dry-run" => opts.dry_run = true,
            "--force" => opts.force = true,
            _ if arg.starts_with("--") => return Err(format!("unknown argument '{arg}'")),
            _ => opts.positional.push(arg),
        }
    }
    Ok(opts)
}

fn print_report(report: &ImportReport) {
    let mode = if report.dry_run {
        " (dry run: nothing written)"
    } else {
        ""
    };
    println!("{} ({}){mode}", report.name, report.importer);
    for line in &report.summary {
        println!("  {line}");
    }
    for line in &report.warnings {
        println!("  warning: {line}");
    }
    for line in &report.notes {
        println!("  note: {line}");
    }
    for file in &report.removed {
        println!("  removed: {file}");
    }
    println!(
        "  {} written, {} unchanged, {} kept, {} removed",
        report.written.len(),
        report.unchanged,
        report.kept.len(),
        report.removed.len()
    );
}

fn run(args: Vec<String>) -> Result<ExitCode, String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or("missing command")?;
    if command == "-h" || command == "--help" {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let opts = parse(args)?;
    let project = opts.project.clone().ok_or("--project is required")?;
    let mut guids = GuidSource::Random;
    match command.as_str() {
        "import" => {
            let name = opts.name.clone().ok_or("--as is required")?;
            if opts.positional.len() > 1 {
                return Err("import takes one source file".into());
            }
            let request = ImportRequest {
                project_dir: project,
                source: opts.positional.first().map(PathBuf::from),
                name,
                overrides: opts.overrides,
                reset_materials: opts.reset_materials,
                dry_run: opts.dry_run,
            };
            match fe_import::import(&request, &mut guids) {
                Ok(report) => {
                    print_report(&report);
                    Ok(ExitCode::SUCCESS)
                }
                Err(e) => {
                    eprintln!("fe-import: {e}");
                    Ok(ExitCode::FAILURE)
                }
            }
        }
        "reimport" => {
            let results = fe_import::reimport(&project, &opts.positional, opts.force, &mut guids)
                .map_err(|e| e.to_string())?;
            let mut failed = 0;
            let mut up_to_date = 0;
            for (name, outcome) in &results {
                match outcome {
                    ReimportOutcome::UpToDate => up_to_date += 1,
                    ReimportOutcome::Reimported(report) => print_report(report),
                    ReimportOutcome::Failed(e) => {
                        failed += 1;
                        eprintln!("fe-import: {name}: {e}");
                    }
                }
            }
            println!(
                "{} reimported, {up_to_date} up to date, {failed} failed",
                results.len() - up_to_date - failed
            );
            Ok(if failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        "list" => {
            let records =
                fe_import::record::find(&project.join("Content")).map_err(|e| e.to_string())?;
            for (name, path) in records {
                match fe_import::record::ImportRecord::load(&path) {
                    Ok(r) => println!(
                        "{name}  <- {} ({}, {} assets)",
                        r.source,
                        r.importer,
                        r.assets.len()
                    ),
                    Err(e) => println!("{name}  (unreadable: {e})"),
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        _ => Err(format!("unknown command '{command}'")),
    }
}
