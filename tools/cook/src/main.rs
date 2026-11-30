//! `fe-cook`: command-line cooker. Usually driven by `fe package` / `fe cook`.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
Usage:
  fe-cook cook --project <DIR> --out <DIR> [--platform Win64] [--config <NAME>]
               [--jobs <N>] [--force] [--db <FILE>]
  fe-cook format --project <DIR> [--check]
  fe-cook registry --project <DIR> [--json]
  fe-cook pak --content <DIR> --out <FILE> [--priority <N>] [--level <N>] [--base <FILE>]
              [--gdeflate]

cook    Incrementally cook project content into <out>: only changed assets and their
        dependents are recooked (D-022), on <N> worker threads (default: one per core).
        --force ignores the cook database. The database defaults to <out>.cookdb.json.
format  Rewrite intermediate files into canonical form (D-008); --check only reports.
registry
        List every intermediate asset (project + engine content) with its GUID, kind and
        references, and every problem (duplicate or nil GUIDs, unresolved references, bad
        bulk sidecars); exit 1 if there are problems.
pak     Write the .fpak container of a cooked content directory (deterministic, zstd
        chunks). --base writes a patch with only the assets that differ from that container;
        give it a higher --priority so it overrides the base when both are mounted.
        --gdeflate compresses textures and meshes with GDeflate (DirectStorage GPU
        decompression; CPU fallback) instead of zstd.";

fn main() -> ExitCode {
    fe_core::profile::init();
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("fe-cook: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[derive(Default)]
struct Options {
    project: Option<PathBuf>,
    out: Option<PathBuf>,
    db: Option<PathBuf>,
    platform: Option<String>,
    config: Option<String>,
    jobs: usize,
    force: bool,
    check: bool,
    json: bool,
    engine_content: Option<PathBuf>,
    content: Option<PathBuf>,
    priority: u32,
    level: Option<i32>,
    base: Option<PathBuf>,
    gdeflate: bool,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut opts = Options::default();
    let mut args = args;
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("missing value for {arg}"));
        match arg.as_str() {
            "--project" => opts.project = Some(PathBuf::from(value()?)),
            "--out" => opts.out = Some(PathBuf::from(value()?)),
            "--db" => opts.db = Some(PathBuf::from(value()?)),
            "--platform" => opts.platform = Some(value()?),
            "--config" => opts.config = Some(value()?),
            "--jobs" => {
                let text = value()?;
                opts.jobs = text
                    .parse()
                    .map_err(|_| format!("invalid --jobs '{text}'"))?;
            }
            "--force" => opts.force = true,
            "--engine-content" => opts.engine_content = Some(PathBuf::from(value()?)),
            "--check" => opts.check = true,
            "--content" => opts.content = Some(PathBuf::from(value()?)),
            "--base" => opts.base = Some(PathBuf::from(value()?)),
            "--priority" => {
                let text = value()?;
                opts.priority = text
                    .parse()
                    .map_err(|_| format!("invalid --priority '{text}'"))?;
            }
            "--level" => {
                let text = value()?;
                opts.level = Some(
                    text.parse()
                        .ok()
                        .filter(|l| (1..=22).contains(l))
                        .ok_or(format!("invalid --level '{text}' (1-22)"))?,
                );
            }
            "--json" => opts.json = true,
            "--gdeflate" => opts.gdeflate = true,
            _ => return Err(format!("unknown argument '{arg}'")),
        }
    }
    Ok(opts)
}

fn run(args: Vec<String>) -> Result<ExitCode, String> {
    let mut args = args.into_iter();
    let command = args.next().ok_or("missing command")?;
    if command == "-h" || command == "--help" {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let opts = parse(args)?;
    if command == "pak" {
        return pak(&opts);
    }
    let project = opts.project.clone().ok_or("--project is required")?;

    match command.as_str() {
        "cook" => {
            let out = opts.out.ok_or("--out is required")?;
            let mut request = fe_cook::CookRequest::new(
                &project,
                &out,
                opts.platform.as_deref().unwrap_or("Win64"),
                opts.config.as_deref().unwrap_or("development"),
            );
            if let Some(db) = opts.db {
                request.db_path = db;
            }
            request.force = opts.force;
            request.jobs = opts.jobs;
            request.engine_content = Some(
                opts.engine_content
                    .clone()
                    .unwrap_or_else(fe_cook::default_engine_content_dir),
            );
            match fe_cook::cook_project(&request) {
                Ok(report) => {
                    if let Some(reason) = &report.full_cook_reason {
                        println!("fe-cook: full cook ({reason})");
                    }
                    for name in &report.cooked {
                        println!("cooked: {name}");
                    }
                    for name in &report.removed {
                        println!("removed: {name}");
                    }
                    println!(
                        "fe-cook {}: {} cooked, {} up to date, {} removed ({} jobs) -> {}",
                        fe_cook::VERSION,
                        report.cooked.len(),
                        report.up_to_date.len(),
                        report.removed.len(),
                        request.worker_count(),
                        out.display()
                    );
                    Ok(ExitCode::SUCCESS)
                }
                Err(e) => {
                    eprintln!("fe-cook: cook failed: {e}");
                    Ok(ExitCode::from(1))
                }
            }
        }
        "format" => match fe_cook::check_format(
            &[
                &project.join("Content"),
                &opts
                    .engine_content
                    .clone()
                    .unwrap_or_else(fe_cook::default_engine_content_dir),
            ],
            !opts.check,
        ) {
            Ok(files) => {
                let verb = if opts.check {
                    "not canonical"
                } else {
                    "rewritten"
                };
                for file in &files {
                    println!("{verb}: {}", file.display());
                }
                let failed = opts.check && !files.is_empty();
                Ok(if failed {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                })
            }
            Err(e) => {
                eprintln!("fe-cook: {e}");
                Ok(ExitCode::from(1))
            }
        },
        "registry" => {
            let engine = opts
                .engine_content
                .clone()
                .unwrap_or_else(fe_cook::default_engine_content_dir);
            let registry = fe_cook::project_registry(&project, Some(&engine));
            let problems: Vec<String> = registry
                .problems()
                .iter()
                .map(ToString::to_string)
                .collect();
            if opts.json {
                let assets: Vec<&fe_cook::registry::Entry> = registry.entries().collect();
                let text = serde_json::to_string_pretty(&serde_json::json!({
                    "assets": assets,
                    "problems": problems,
                }))
                .map_err(|e| e.to_string())?;
                println!("{text}");
            } else {
                let mut assets: Vec<&fe_cook::registry::Entry> = registry.entries().collect();
                assets.sort_by(|a, b| a.name.cmp(&b.name));
                for a in &assets {
                    println!(
                        "{}  {:<12} {}  ({} references)",
                        a.guid,
                        a.format,
                        a.name,
                        a.references.len()
                    );
                }
                for p in &problems {
                    println!("problem: {p}");
                }
                println!(
                    "fe-cook: {} assets, {} problems",
                    assets.len(),
                    problems.len()
                );
            }
            Ok(if problems.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            })
        }
        other => Err(format!("unknown command '{other}'")),
    }
}

fn pak(opts: &Options) -> Result<ExitCode, String> {
    let content = opts.content.as_ref().ok_or("--content is required")?;
    let out = opts.out.as_ref().ok_or("--out is required")?;
    let options = fe_cook::pak::PakOptions {
        priority: opts.priority,
        level: opts.level.unwrap_or(fe_cook::pak::DEFAULT_LEVEL),
        base: opts.base.clone(),
        gpu_compression: opts.gdeflate,
    };
    let started = std::time::Instant::now();
    match fe_cook::pak::write_pak(content, out, &options) {
        Ok(r) => {
            println!(
                "fe-cook pak: {} assets ({} unchanged, {} stored), {:.1} MiB -> {:.1} MiB in {:.2} s -> {}",
                r.assets,
                r.unchanged,
                r.stored,
                r.bytes_in as f64 / (1024.0 * 1024.0),
                r.file_size as f64 / (1024.0 * 1024.0),
                started.elapsed().as_secs_f64(),
                out.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            eprintln!("fe-cook: pak failed: {e}");
            Ok(ExitCode::from(1))
        }
    }
}
