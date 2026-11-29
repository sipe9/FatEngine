//! `fe-shader`: GPU type header generation and ad-hoc shader compiles.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use fe_shader::{Dxc, EntryRequest, Stage, resolve};

const USAGE: &str = "\
Usage:
  fe-shader gen-types [--check] [--out <FILE>]
  fe-shader compile <LOGICAL PATH> --entry <NAME> --stage <STAGE> [--define NAME=VALUE]...
                    [--root <DIR>] [--out <FILE>]

gen-types  Writes the HLSL declarations of every #[derive(GpuStruct)] type registered in
           fe_render::types::gpu_types() (default: engine/content/Shaders/Generated/GpuTypes.hlsl).
           --check only reports whether the file is up to date (exit 1 if not).
compile    Compiles one entry point (stages: compute, amplification, mesh, vertex, pixel).
           Paths are logical: '<root>/Engine/Shaders/Fill.hlsl' is 'Engine/Shaders/Fill.hlsl';
           the root defaults to the directory that contains the engine content mount.";

fn engine_content() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../engine/content")
}

fn default_header() -> PathBuf {
    engine_content().join("Shaders/Generated/GpuTypes.hlsl")
}

fn gen_types(args: &[String]) -> Result<ExitCode, String> {
    let mut check = false;
    let mut out = default_header();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--check" => check = true,
            "--out" => out = PathBuf::from(it.next().ok_or("missing value for --out")?),
            _ => return Err(format!("unknown argument '{arg}'")),
        }
    }
    let header = fe_gpu_types::hlsl_header(&fe_render::types::gpu_types());
    let current = std::fs::read_to_string(&out).unwrap_or_default();
    if check {
        if current == header {
            println!("fe-shader: {} is up to date", out.display());
            return Ok(ExitCode::SUCCESS);
        }
        eprintln!(
            "fe-shader: {} is stale; run `fe shader gen-types`",
            out.display()
        );
        return Ok(ExitCode::FAILURE);
    }
    if current != header {
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&out, header).map_err(|e| format!("{}: {e}", out.display()))?;
        println!("fe-shader: wrote {}", out.display());
    } else {
        println!("fe-shader: {} unchanged", out.display());
    }
    Ok(ExitCode::SUCCESS)
}

fn compile(args: &[String]) -> Result<ExitCode, String> {
    let mut main = None;
    let mut entry = None;
    let mut stage = None;
    let mut defines = BTreeMap::new();
    // The mount root: `<root>/Engine/...` resolves engine content.
    let mut root: Option<PathBuf> = None;
    let mut out = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("missing value for {arg}"));
        match arg.as_str() {
            "--entry" => entry = Some(value()?),
            "--stage" => {
                let v = value()?;
                stage = Some(serde_plain_stage(&v).ok_or(format!("unknown stage '{v}'"))?);
            }
            "--define" => {
                let v = value()?;
                let (k, val) = v.split_once('=').unwrap_or((v.as_str(), "1"));
                defines.insert(k.to_owned(), val.to_owned());
            }
            "--root" => root = Some(PathBuf::from(value()?)),
            "--out" => out = Some(PathBuf::from(value()?)),
            path if main.is_none() && !path.starts_with('-') => main = Some(path.to_owned()),
            _ => return Err(format!("unknown argument '{arg}'")),
        }
    }
    let main = main.ok_or("missing shader path")?;
    let request = EntryRequest {
        entry: entry.ok_or("missing --entry")?,
        stage: stage.ok_or("missing --stage")?,
        defines,
    };
    let read = |logical: &str| -> Result<Vec<u8>, String> {
        let path = match (&root, logical.strip_prefix("Engine/")) {
            (None, Some(rest)) => engine_content().join(rest),
            (Some(r), _) => r.join(logical),
            (None, None) => PathBuf::from(logical),
        };
        std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))
    };
    let sources = resolve(&main, read).map_err(|e| e.to_string())?;
    let dxc = Dxc::shared().map_err(|e| e.to_string())?;
    let compiled = dxc.compile(&sources, &request).map_err(|e| e.to_string())?;
    println!(
        "fe-shader: {} '{}' ({}): {} bytes, {} source files, {}",
        main,
        request.entry,
        request.stage.profile(),
        compiled.bytecode.len(),
        sources.files.len(),
        dxc.identity()
    );
    if let Some(out) = out {
        std::fs::write(&out, &compiled.bytecode).map_err(|e| format!("{}: {e}", out.display()))?;
    }
    Ok(ExitCode::SUCCESS)
}

fn serde_plain_stage(text: &str) -> Option<Stage> {
    [
        Stage::Compute,
        Stage::Amplification,
        Stage::Mesh,
        Stage::Vertex,
        Stage::Pixel,
    ]
    .into_iter()
    .find(|s| s.as_str() == text)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("gen-types") => gen_types(&args[1..]),
        Some("compile") => compile(&args[1..]),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => Err("expected a command".to_owned()),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("fe-shader: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
