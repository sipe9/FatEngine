//! `fe_fuzz`: mutation fuzzing of everything that reads untrusted bytes (asset-pipeline.md:
//! validation; TESTING.md: fuzzing), on stable Rust and every platform.
//!
//! Each [`Target`] runs one reader on an input; a panic is a failure (readers must return
//! errors for any input). Inputs start from valid seeds built in code (a real container, a
//! GDeflate stream, OBJ/MTL, glTF/GLB, PNG, intermediate files, cooked assets) and are mutated
//! by a deterministic generator (bit flips, interesting values, inserts, deletes, copies,
//! splices, truncations), so a run is reproducible from its seed. Failing inputs are written to
//! `fuzz/crashes/<target>/`; once fixed they move to `fuzz/regressions/<target>/`, which every
//! run replays first.
//!
//! What this cannot find: undefined behaviour that does not panic (no sanitizers on stable
//! Windows). `cargo-fuzz` with AddressSanitizer on a nightly Linux runner is the follow-up.

pub mod targets;

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A fuzz target: a reader that must not panic on any input.
pub struct Target {
    pub name: &'static str,
    /// Inputs longer than this are truncated (readers' size limits are tested separately).
    pub max_len: usize,
    pub run: fn(&[u8]),
    pub seeds: fn() -> Vec<Vec<u8>>,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// splitmix64.
#[derive(Debug, Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

const INTERESTING: [u8; 8] = [0x00, 0x01, 0x7F, 0x80, 0xFF, 0x20, 0x2C, 0x0A];

/// One to four random mutations of `input` (`other` is a splice partner).
pub fn mutate(rng: &mut Rng, input: &[u8], other: &[u8], max_len: usize) -> Vec<u8> {
    let mut data = input.to_vec();
    for _ in 0..1 + rng.below(4) {
        let len = data.len();
        match rng.below(8) {
            0 if len > 0 => {
                let i = rng.below(len);
                data[i] ^= 1 << rng.below(8);
            }
            1 if len > 0 => {
                let i = rng.below(len);
                data[i] = INTERESTING[rng.below(INTERESTING.len())];
            }
            2 => {
                let i = rng.below(len + 1);
                let n = 1 + rng.below(16);
                let bytes: Vec<u8> = (0..n).map(|_| rng.next_u64() as u8).collect();
                data.splice(i..i, bytes);
            }
            3 if len > 0 => {
                let i = rng.below(len);
                let n = 1 + rng.below((len - i).min(64));
                data.drain(i..i + n);
            }
            4 if len > 1 => {
                // Copy a range over another place (duplicated structure).
                let from = rng.below(len);
                let n = 1 + rng.below((len - from).min(64));
                let chunk = data[from..from + n].to_vec();
                let to = rng.below(len);
                for (k, b) in chunk.into_iter().enumerate() {
                    if to + k < data.len() {
                        data[to + k] = b;
                    }
                }
            }
            5 if !other.is_empty() => {
                // Splice the tail of another seed in.
                let cut = rng.below(len + 1);
                let from = rng.below(other.len());
                data.truncate(cut);
                data.extend_from_slice(&other[from..]);
            }
            6 if len > 0 => {
                data.truncate(rng.below(len));
            }
            7 if len >= 4 => {
                // A little-endian integer field set to an extreme.
                let i = rng.below(len - 3);
                let v: u32 = [0, 1, 0x7FFF_FFFF, 0x8000_0000, u32::MAX][rng.below(5)];
                data[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
            _ => {}
        }
    }
    data.truncate(max_len);
    data
}

/// The panic message, if `run` panicked on `input`.
pub fn panics(target: &Target, input: &[u8]) -> Option<String> {
    std::panic::catch_unwind(AssertUnwindSafe(|| (target.run)(input)))
        .err()
        .map(|payload| {
            payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".to_owned())
        })
}

/// How long a run goes on.
#[derive(Debug, Clone, Copy)]
pub enum Budget {
    Iterations(u64),
    Time(Duration),
}

/// What a run found.
#[derive(Debug, Default)]
pub struct Outcome {
    pub iterations: u64,
    /// (input, panic message), deduplicated by message.
    pub crashes: Vec<(Vec<u8>, String)>,
}

/// Fuzzes `target`: regressions first, then the seeds, then mutations, until the budget ends.
pub fn fuzz(target: &Target, budget: Budget, seed: u64, regressions: &[Vec<u8>]) -> Outcome {
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let mut outcome = Outcome::default();
    let record = |input: &[u8], outcome: &mut Outcome| {
        if let Some(message) = panics(target, input)
            && !outcome.crashes.iter().any(|(_, m)| *m == message)
        {
            outcome.crashes.push((input.to_vec(), message));
        }
        outcome.iterations += 1;
    };
    for input in regressions {
        record(input, &mut outcome);
    }
    let seeds = (target.seeds)();
    for s in &seeds {
        record(s, &mut outcome);
    }
    let mut rng = Rng(seed ^ blake3::hash(target.name.as_bytes()).as_bytes()[0] as u64);
    let start = Instant::now();
    if !seeds.is_empty() {
        loop {
            let done = match budget {
                Budget::Iterations(n) => outcome.iterations >= n,
                Budget::Time(t) => start.elapsed() >= t,
            };
            if done {
                break;
            }
            let base = &seeds[rng.below(seeds.len())];
            let other = &seeds[rng.below(seeds.len())];
            let input = mutate(&mut rng, base, other, target.max_len);
            record(&input, &mut outcome);
        }
    }
    std::panic::set_hook(hook);
    outcome
}

/// Inputs saved under `dir/<target>/` (regressions).
pub fn load_dir(dir: &Path, target: &str) -> Vec<Vec<u8>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir.join(target))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|p| std::fs::read(p).ok())
        .collect()
}

/// Saves a crashing input as `dir/<target>/<hash>.bin`.
pub fn save(dir: &Path, target: &str, input: &[u8]) -> std::io::Result<PathBuf> {
    let path = dir
        .join(target)
        .join(format!("{}.bin", &blake3::hash(input).to_hex()[..16]));
    std::fs::create_dir_all(path.parent().unwrap_or(dir))?;
    std::fs::write(&path, input)?;
    Ok(path)
}

/// The repository's `fuzz/` directory.
pub fn repo_fuzz_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz")
}

#[cfg(test)]
mod tests;
