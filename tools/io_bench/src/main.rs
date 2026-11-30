//! `fe-io-bench`: throughput and latency of the I/O scheduler (M3.7), per backend.
//!
//! Workloads, each on a fresh scheduler over a data file of random (incompressible) bytes:
//! - **pages:** 64 KiB reads at random aligned offsets, all submitted at once (streaming pages);
//! - **large:** 4 MiB reads (whole textures);
//! - **mixed:** a flood of 256 KiB background reads, and a critical 64 KiB read every 2 ms on
//!   top: critical latency should stay near one read, not the flood's drain time;
//! - **gdeflate:** a compressible 64 MiB region stored as GDeflate, read and decompressed
//!   (on the CPU for the thread backends, by DirectStorage otherwise).
//!
//! Buffered thread reads come from the OS file cache after the first run; the unbuffered and
//! DirectStorage backends read the device.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use fe_io::gdeflate;
use fe_io::sched::{IoFile, IoPriority, IoScheduler, ReadRequest};

const USAGE: &str = "\
Usage:
  fe-io-bench [--dir <DIR>] [--size-mib <N>] [--backend threads|unbuffered|dstorage|all]
              [--json <FILE>]

Measures read throughput and latency percentiles of the I/O scheduler on a data file in
<DIR> (default target/io-bench, created once, <N> MiB, default 1024).";

const MIB: u64 = 1024 * 1024;
const PAGE: u64 = 64 * 1024;

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("fe-io-bench: {message}\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// The data file: `size` random bytes, then a GDeflate stream of compressible bytes.
/// Returns (path, GDeflate offset, stored size, uncompressed size).
fn prepare(dir: &Path, size: u64) -> Result<(PathBuf, u64, u64, u64), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("data-{}m.bin", size / MIB));
    let source: Vec<u8> = (0..64 * MIB as usize)
        .map(|i| ((i / 7) % 256) as u8 ^ ((i * 13) % 5) as u8)
        .collect();
    let stream = gdeflate::compress(&source, gdeflate::DEFAULT_LEVEL)?;
    let expected = size + stream.len() as u64;
    if std::fs::metadata(&path).map(|m| m.len()).ok() != Some(expected) {
        eprintln!("writing {} ({} MiB)...", path.display(), expected / MIB);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut data = Vec::with_capacity(expected as usize);
        while (data.len() as u64) < size {
            data.extend_from_slice(&rng.next().to_le_bytes());
        }
        data.truncate(size as usize);
        data.extend_from_slice(&stream);
        std::fs::write(&path, data).map_err(|e| e.to_string())?;
    }
    Ok((path, size, stream.len() as u64, source.len() as u64))
}

#[derive(Debug, Default)]
struct Measured {
    seconds: f64,
    bytes: u64,
    latencies_ms: Vec<f64>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let k = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[k]
}

/// Submits every request at once and waits; latencies are submit → callback.
fn run_batch(
    sched: &IoScheduler,
    requests: Vec<ReadRequest>,
    decompress: bool,
) -> Result<Measured, String> {
    let start = Instant::now();
    let (sender, receiver) = mpsc::channel();
    let count = requests.len();
    for request in requests {
        let sender = sender.clone();
        let submitted = Instant::now();
        let size = request.gdeflate_size;
        sched.read(request, move |r| {
            let result = r.map_err(|e| e.to_string()).and_then(|data| {
                // CPU fallback: decompress here (the thread backends return the stream).
                if decompress
                    && let Some(size) = size
                    && !data.decompressed
                {
                    gdeflate::decompress(&data.bytes, size as usize).map(|b| b.len() as u64)
                } else {
                    Ok(data.bytes.len() as u64)
                }
            });
            let _ = sender.send((submitted.elapsed(), result));
        });
    }
    drop(sender);
    let mut measured = Measured::default();
    for (latency, result) in receiver.iter().take(count) {
        measured.bytes += result?;
        measured.latencies_ms.push(latency.as_secs_f64() * 1e3);
    }
    measured.seconds = start.elapsed().as_secs_f64();
    measured.latencies_ms.sort_by(f64::total_cmp);
    Ok(measured)
}

fn random_reads(
    file: &Arc<IoFile>,
    data_size: u64,
    len: u64,
    count: usize,
    seed: u64,
    priority: IoPriority,
) -> Vec<ReadRequest> {
    let mut rng = Rng(seed);
    let slots = (data_size - len) / PAGE;
    (0..count)
        .map(|_| ReadRequest::new(Arc::clone(file), (rng.next() % slots) * PAGE, len, priority))
        .collect()
}

/// The mixed workload: (background throughput, critical latencies).
fn run_mixed(
    sched: &IoScheduler,
    file: &Arc<IoFile>,
    data_size: u64,
) -> Result<(Measured, Measured), String> {
    let background = random_reads(file, data_size, 256 * 1024, 4096, 7, IoPriority::Background);
    let bg_done = Arc::new(Mutex::new(Measured::default()));
    let (bg_sender, bg_receiver) = mpsc::channel::<Result<u64, String>>();
    let start = Instant::now();
    for request in background {
        let sender = bg_sender.clone();
        sched.read(request, move |r| {
            let _ = sender.send(r.map(|d| d.bytes.len() as u64).map_err(|e| e.to_string()));
        });
    }
    drop(bg_sender);
    // Critical reads on a fixed cadence while the flood drains.
    let critical = random_reads(file, data_size, PAGE, 200, 99, IoPriority::Critical);
    let crit = Arc::new(Mutex::new(Measured::default()));
    let (c_sender, c_receiver) = mpsc::channel::<()>();
    for request in critical {
        let crit = Arc::clone(&crit);
        let sender = c_sender.clone();
        let submitted = Instant::now();
        sched.read(request, move |r| {
            if let Ok(d) = r {
                let mut m = crit
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                m.bytes += d.bytes.len() as u64;
                m.latencies_ms.push(submitted.elapsed().as_secs_f64() * 1e3);
            }
            let _ = sender.send(());
        });
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(c_sender);
    for () in c_receiver {}
    let mut bg = bg_done
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for r in bg_receiver {
        bg.bytes += r?;
    }
    bg.seconds = start.elapsed().as_secs_f64();
    let mut c = std::mem::take(
        &mut *crit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    c.latencies_ms.sort_by(f64::total_cmp);
    Ok((std::mem::take(&mut *bg), c))
}

fn scheduler(backend: &str) -> Result<IoScheduler, String> {
    match backend {
        "threads" => Ok(IoScheduler::with_threads(
            fe_io::sched::DEFAULT_IO_THREADS,
            false,
        )),
        "unbuffered" => Ok(IoScheduler::with_threads(
            fe_io::sched::DEFAULT_IO_THREADS,
            true,
        )),
        "dstorage" => {
            let dir = std::env::var_os("FE_DSTORAGE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                        .join("../../target/thirdparty/directstorage-1.2.2")
                });
            IoScheduler::direct_storage(Some(&dir))
        }
        other => Err(format!("unknown backend '{other}'")),
    }
}

fn mibps(m: &Measured) -> f64 {
    m.bytes as f64 / MIB as f64 / m.seconds.max(1e-9)
}

fn run(args: Vec<String>) -> Result<(), String> {
    let mut dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/io-bench");
    let mut size = 1024 * MIB;
    let mut backends = vec!["threads", "unbuffered", "dstorage"];
    let mut json: Option<PathBuf> = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("missing value for {arg}"));
        match arg.as_str() {
            "--dir" => dir = PathBuf::from(value()?),
            "--size-mib" => size = value()?.parse::<u64>().map_err(|e| e.to_string())? * MIB,
            "--backend" => {
                let v = value()?;
                backends = match v.as_str() {
                    "all" => vec!["threads", "unbuffered", "dstorage"],
                    "threads" => vec!["threads"],
                    "unbuffered" => vec!["unbuffered"],
                    "dstorage" => vec!["dstorage"],
                    other => return Err(format!("unknown backend '{other}'")),
                };
            }
            "--json" => json = Some(PathBuf::from(value()?)),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ => return Err(format!("unknown argument '{arg}'")),
        }
    }
    let (path, gd_offset, gd_stored, gd_size) = prepare(&dir, size)?;
    let mut results = serde_json::Map::new();
    println!(
        "{:<11} {:>12} {:>9} {:>9} | {:>11} | {:>12} {:>9} {:>9} | {:>12}",
        "backend",
        "pages MiB/s",
        "p50 ms",
        "p99 ms",
        "large MiB/s",
        "flood MiB/s",
        "crit p50",
        "crit p99",
        "gdefl MiB/s"
    );
    for backend in backends {
        let sched = match scheduler(backend) {
            Ok(s) => s,
            Err(e) => {
                println!("{backend:<11} unavailable: {e}");
                continue;
            }
        };
        let file = sched.open(&path).map_err(|e| e.to_string())?;
        let pages = run_batch(
            &sched,
            random_reads(&file, size, PAGE, 8192, 1, IoPriority::Normal),
            false,
        )?;
        let large = run_batch(
            &sched,
            random_reads(&file, size, 4 * MIB, 128, 2, IoPriority::Normal),
            false,
        )?;
        let (flood, critical) = run_mixed(&sched, &file, size)?;
        let gd_requests: Vec<ReadRequest> = (0..8)
            .map(|_| {
                let mut r =
                    ReadRequest::new(Arc::clone(&file), gd_offset, gd_stored, IoPriority::Normal);
                r.gdeflate_size = Some(gd_size);
                r
            })
            .collect();
        let gd = run_batch(&sched, gd_requests, true)?;
        println!(
            "{:<11} {:>12.0} {:>9.2} {:>9.2} | {:>11.0} | {:>12.0} {:>9.2} {:>9.2} | {:>12.0}",
            backend,
            mibps(&pages),
            percentile(&pages.latencies_ms, 0.5),
            percentile(&pages.latencies_ms, 0.99),
            mibps(&large),
            mibps(&flood),
            percentile(&critical.latencies_ms, 0.5),
            percentile(&critical.latencies_ms, 0.99),
            mibps(&gd),
        );
        results.insert(
            backend.to_owned(),
            serde_json::json!({
                "pages_mibps": mibps(&pages),
                "pages_p50_ms": percentile(&pages.latencies_ms, 0.5),
                "pages_p99_ms": percentile(&pages.latencies_ms, 0.99),
                "large_mibps": mibps(&large),
                "flood_mibps": mibps(&flood),
                "critical_p50_ms": percentile(&critical.latencies_ms, 0.5),
                "critical_p99_ms": percentile(&critical.latencies_ms, 0.99),
                "gdeflate_mibps": mibps(&gd),
                "queue_depth_peak": sched.stats().peak_in_flight,
            }),
        );
    }
    if let Some(out) = json {
        let doc = serde_json::json!({ "data_mib": size / MIB, "results": results });
        std::fs::write(
            &out,
            serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())? + "\n",
        )
        .map_err(|e| format!("{}: {e}", out.display()))?;
    }
    Ok(())
}
