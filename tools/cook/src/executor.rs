//! Executors (D-023): where a [`CookJob`] runs.
//!
//! - **Threads:** `execute_job` on the cook's own worker threads (the default).
//! - **Processes:** `fe-cook worker` processes, one per cook thread, reading jobs on stdin and
//!   writing results on stdout. A crashing processor (abort, access violation, out of memory)
//!   takes down only its worker: the job is retried once in a fresh worker, then reported with
//!   the asset's name instead of killing the cook. Output is identical to the thread executor.
//!
//! Wire format (both directions little-endian, length-prefixed frames of `u64` length + bytes):
//! request = one frame, the JSON [`CookJob`]; response = a status byte, then for `0` (ok) a
//! JSON [`AssetRecord`] frame and an output frame, for `1` (cook error) a message frame.

use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::db::AssetRecord;
use crate::session::{CookJob, JobResult, LocalInput, execute_job};
use crate::{CookError, processors};

/// Where cook jobs run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ExecutorKind {
    #[default]
    Threads,
    /// `exe worker ...` processes (`exe` is `fe-cook`).
    Processes { exe: PathBuf },
}

/// Test hook: a worker aborts on the job of this asset name.
const CRASH_ENV: &str = "FE_COOK_WORKER_CRASH";
/// Test hook: with a marker path, the worker aborts only if the marker does not exist yet
/// (creating it), so a retry succeeds.
const CRASH_MARKER_ENV: &str = "FE_COOK_WORKER_CRASH_MARKER";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn write_frame(w: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    w.write_all(&(bytes.len() as u64).to_le_bytes())?;
    w.write_all(bytes)
}

fn read_frame(r: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 8];
    r.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len > 1 << 34 {
        return Err(std::io::Error::other(format!("frame of {len} bytes")));
    }
    let mut bytes = vec![0u8; len as usize];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Worker {
    /// One request/response; `Err` means the worker is gone (crashed or broken pipe).
    fn call(&mut self, request: &[u8]) -> std::io::Result<Result<JobResult, String>> {
        write_frame(&mut self.stdin, request)?;
        self.stdin.flush()?;
        let mut status = [0u8; 1];
        self.stdout.read_exact(&mut status)?;
        match status[0] {
            0 => {
                let record: AssetRecord = serde_json::from_slice(&read_frame(&mut self.stdout)?)
                    .map_err(std::io::Error::other)?;
                let bytes = read_frame(&mut self.stdout)?;
                Ok(Ok(JobResult { record, bytes }))
            }
            1 => Ok(Err(
                String::from_utf8_lossy(&read_frame(&mut self.stdout)?).into_owned()
            )),
            other => Err(std::io::Error::other(format!("bad worker status {other}"))),
        }
    }
}

/// Worker processes for one cook.
pub struct WorkerPool {
    exe: PathBuf,
    input: LocalInput,
    idle: Mutex<Vec<Worker>>,
    spawned: AtomicU64,
    crashes: AtomicU64,
}

impl std::fmt::Debug for WorkerPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPool")
            .field("exe", &self.exe)
            .field("spawned", &self.spawned.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl WorkerPool {
    pub fn new(exe: &Path, input: &LocalInput) -> WorkerPool {
        WorkerPool {
            exe: exe.to_path_buf(),
            input: input.clone(),
            idle: Mutex::new(Vec::new()),
            spawned: AtomicU64::new(0),
            crashes: AtomicU64::new(0),
        }
    }

    /// Workers started so far (crashed ones are replaced).
    pub fn spawned(&self) -> u64 {
        self.spawned.load(Ordering::Relaxed)
    }

    /// Workers that died mid-job.
    pub fn crashes(&self) -> u64 {
        self.crashes.load(Ordering::Relaxed)
    }

    fn spawn(&self) -> Result<Worker, CookError> {
        let mut command = Command::new(&self.exe);
        command
            .arg("worker")
            .arg("--project")
            .arg(&self.input.project_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(engine) = &self.input.engine_content {
            command.arg("--engine-content").arg(engine);
        }
        let mut child = command
            .spawn()
            .map_err(|e| CookError::Worker(format!("cannot start {}: {e}", self.exe.display())))?;
        self.spawned.fetch_add(1, Ordering::Relaxed);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| CookError::Worker("worker has no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CookError::Worker("worker has no stdout".into()))?;
        Ok(Worker {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// Runs `job` in a worker; a crash is retried once in a fresh worker.
    pub fn run(&self, job: &CookJob) -> Result<JobResult, CookError> {
        let request = serde_json::to_vec(job).map_err(|e| CookError::Worker(e.to_string()))?;
        let mut last_crash = String::new();
        for _attempt in 0..2 {
            let worker = lock(&self.idle).pop();
            let mut worker = match worker {
                Some(w) => w,
                None => self.spawn()?,
            };
            match worker.call(&request) {
                Ok(outcome) => {
                    lock(&self.idle).push(worker);
                    return outcome.map_err(CookError::Worker);
                }
                Err(e) => {
                    self.crashes.fetch_add(1, Ordering::Relaxed);
                    let _ = worker.child.kill();
                    let status = worker
                        .child
                        .wait()
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    last_crash = format!("{e} ({status})");
                }
            }
        }
        Err(CookError::WorkerCrashed {
            asset: job.name.clone(),
            detail: last_crash,
        })
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        for mut worker in lock(&self.idle).drain(..) {
            // Closing stdin ends the worker's loop.
            drop(worker.stdin);
            let _ = worker.child.wait();
        }
    }
}

/// The `fe-cook worker` loop: jobs from stdin, results to stdout, until stdin closes.
pub fn worker_main(project_dir: &Path, engine_content: Option<&Path>) -> std::io::Result<()> {
    let input = LocalInput {
        project_dir: project_dir.to_path_buf(),
        engine_content: engine_content.map(Path::to_path_buf),
    };
    let processors = processors::default_processors();
    let crash_on = std::env::var(CRASH_ENV).ok();
    let crash_marker = std::env::var_os(CRASH_MARKER_ENV).map(PathBuf::from);
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    loop {
        let request = match read_frame(&mut reader) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(e),
        };
        let job: CookJob = serde_json::from_slice(&request).map_err(std::io::Error::other)?;
        if crash_on.as_deref() == Some(job.name.as_str()) {
            match &crash_marker {
                // Crash once: the marker records it, the retry proceeds.
                Some(marker) if marker.exists() => {}
                Some(marker) => {
                    let _ = std::fs::write(marker, b"crashed");
                    std::process::abort();
                }
                None => std::process::abort(),
            }
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute_job(&job, &processors, &input)
        }))
        .unwrap_or_else(|_| {
            Err(CookError::Worker(format!(
                "processor panicked on {}",
                job.name
            )))
        });
        match result {
            Ok(result) => {
                out.write_all(&[0])?;
                write_frame(
                    &mut out,
                    &serde_json::to_vec(&result.record).map_err(std::io::Error::other)?,
                )?;
                write_frame(&mut out, &result.bytes)?;
            }
            Err(e) => {
                out.write_all(&[1])?;
                write_frame(&mut out, e.to_string().as_bytes())?;
            }
        }
        out.flush()?;
    }
}
