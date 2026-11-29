//! `fe-gpu`: lists GPU adapters with their capabilities and the D-003 verdict.
//!
//! Exit code 0 if `--gpu auto` would find a usable adapter (or the `--gpu` adapter could be
//! created), 5 (environment) otherwise, 2 for usage errors.

use std::process::ExitCode;

use fe_rhi::{AdapterSelect, Capabilities, DebugLevel};

const USAGE: &str = "\
Usage: fe-gpu [info] [--json] [--gpu auto|warp|<index>] [--gpu-debug off|layer|gbv]

Lists every GPU adapter (high-performance first) and WARP with its capabilities and whether it
meets the minimum hardware baseline (D-003: DirectX 12 Ultimate + enhanced barriers), then
creates a device on the --gpu adapter (default auto) and reports it.";

const EXIT_USAGE: u8 = 2;
const EXIT_ENVIRONMENT: u8 = 5;

struct Options {
    json: bool,
    select: AdapterSelect,
    debug: DebugLevel,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut opts = Options {
        json: false,
        select: AdapterSelect::Auto,
        debug: DebugLevel::Off,
    };
    let mut args = args.peekable();
    if args.peek().map(String::as_str) == Some("info") {
        args.next();
    }
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("missing value for {arg}"));
        match arg.as_str() {
            "--json" => opts.json = true,
            "--gpu" => {
                let v = value()?;
                opts.select = AdapterSelect::parse(&v).ok_or(format!("invalid --gpu '{v}'"))?;
            }
            "--gpu-debug" => {
                let v = value()?;
                opts.debug = DebugLevel::parse(&v).ok_or(format!("invalid --gpu-debug '{v}'"))?;
            }
            "-h" | "--help" => return Err(String::new()),
            _ => return Err(format!("unknown argument '{arg}'")),
        }
    }
    Ok(opts)
}

fn caps_line(c: &Capabilities) -> String {
    let yes = |b: bool| if b { "yes" } else { "no" };
    format!(
        "FL {} · SM {} · binding tier {} · mesh {} · DXR {} · int64 atomics {}/{} · enhanced \
         barriers {} · sampler feedback {} · VRS {} · wave {}..{} · ReBAR {} · UMA {}",
        c.feature_level,
        c.shader_model,
        c.resource_binding_tier,
        c.mesh_shader_tier,
        c.raytracing_tier,
        yes(c.atomic_int64_typed_resource),
        yes(c.atomic_int64_descriptor_heap_resource),
        yes(c.enhanced_barriers),
        c.sampler_feedback_tier,
        c.variable_shading_rate_tier,
        c.wave_lane_count_min,
        c.wave_lane_count_max,
        yes(c.gpu_upload_heap),
        yes(c.uma),
    )
}

#[cfg(windows)]
fn run(opts: &Options) -> Result<bool, String> {
    use fe_rhi::InstanceDesc;
    use fe_rhi_d3d12::{Adapter, Instance};

    let instance = Instance::new(InstanceDesc {
        debug: opts.debug,
        dred: true,
    })
    .map_err(|e| e.to_string())?;
    let adapters = instance.adapters().map_err(|e| e.to_string())?;
    let warp = instance.warp_adapter().ok();
    let device = instance.create_device(opts.select);
    let ok = device.is_ok();

    if opts.json {
        let report = serde_json::json!({
            "backend": fe_rhi_d3d12::BACKEND,
            "debug": instance.debug_level(),
            "adapters": adapters.iter().map(Adapter::report).collect::<Vec<_>>(),
            "warp": warp.as_ref().map(Adapter::report),
            "select": opts.select.to_string(),
            "device": match &device {
                Ok(d) => d.report(),
                Err(e) => serde_json::json!({ "error": e.to_string() }),
            },
        });
        println!("{report:#}");
        return Ok(ok);
    }

    println!(
        "FatEngine GPU report ({}, validation: {})",
        fe_rhi_d3d12::BACKEND,
        instance.debug_level().as_str()
    );
    let print = |label: String, a: &Adapter| {
        println!("{label} {}", a.info.summary());
        match &a.caps {
            Some(c) => println!("      {}", caps_line(c)),
            None => println!("      no Direct3D 12 support"),
        }
        let unmet = a.unmet();
        if unmet.is_empty() {
            println!("      D-003 baseline: met");
        } else {
            for u in unmet {
                println!("      D-003 baseline: missing {u}");
            }
        }
    };
    for a in &adapters {
        print(format!("[{}]", a.info.index), a);
    }
    if let Some(w) = &warp {
        print("[warp]".to_owned(), w);
    }
    match &device {
        Ok(d) => println!(
            "--gpu {} → {} (validation messages {})",
            opts.select,
            d.info().name,
            if d.validation_routed() {
                "logged"
            } else {
                "off"
            }
        ),
        Err(e) => println!("--gpu {} → error: {e}", opts.select),
    }
    Ok(ok)
}

#[cfg(not(windows))]
fn run(_opts: &Options) -> Result<bool, String> {
    Err("no RHI backend for this platform yet (Vulkan and Metal arrive in M12)".to_owned())
}

fn main() -> ExitCode {
    let _ = fe_core::log::init(Some("warn"));
    let opts = match parse(std::env::args().skip(1)) {
        Ok(opts) => opts,
        Err(message) => {
            if message.is_empty() {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            eprintln!("fe-gpu: {message}\n\n{USAGE}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match run(&opts) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(EXIT_ENVIRONMENT),
        Err(message) => {
            eprintln!("fe-gpu: {message}");
            ExitCode::from(EXIT_ENVIRONMENT)
        }
    }
}
