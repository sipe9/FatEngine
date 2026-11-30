//! `fe-fuzz`: longer fuzz runs than `cargo test` does.

use std::process::ExitCode;
use std::time::Duration;

use fe_fuzz::{Budget, fuzz, load_dir, repo_fuzz_dir, save, targets};

const USAGE: &str = "\
Usage:
  fe-fuzz run [<TARGET>|all] [--seconds <N>] [--seed <N>]
  fe-fuzz replay <TARGET> <FILE>
  fe-fuzz list

run   Fuzz the target(s) for N seconds each (default 30) from a seed (default: time-based,
      printed so a failure can be reproduced). Crashing inputs go to fuzz/crashes/<target>/;
      fuzz/regressions/<target>/ is replayed first. Exit 1 if anything panicked.
replay  Run one input with the normal panic report (location, RUST_BACKTRACE).";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("replay") => {
            let (Some(name), Some(file)) = (args.get(1), args.get(2)) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let Some(target) = targets::all().into_iter().find(|t| t.name == name) else {
                eprintln!("fe-fuzz: unknown target '{name}'");
                return ExitCode::from(2);
            };
            match std::fs::read(file) {
                Ok(input) => {
                    (target.run)(&input);
                    println!("{name}: no panic");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("fe-fuzz: {file}: {e}");
                    ExitCode::from(2)
                }
            }
        }
        Some("list") => {
            for t in targets::all() {
                println!("{}", t.name);
            }
            ExitCode::SUCCESS
        }
        Some("run") => {
            let mut which = "all".to_owned();
            let mut seconds = 30u64;
            let mut seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(1, |d| d.as_secs());
            let mut it = args.iter().skip(1);
            while let Some(a) = it.next() {
                match a.as_str() {
                    "--seconds" => {
                        seconds = it.next().and_then(|v| v.parse().ok()).unwrap_or(seconds)
                    }
                    "--seed" => seed = it.next().and_then(|v| v.parse().ok()).unwrap_or(seed),
                    name => which = name.to_owned(),
                }
            }
            let dir = repo_fuzz_dir();
            let mut failed = false;
            for target in targets::all() {
                if which != "all" && which != target.name {
                    continue;
                }
                let regressions = load_dir(&dir.join("regressions"), target.name);
                let outcome = fuzz(
                    &target,
                    Budget::Time(Duration::from_secs(seconds)),
                    seed,
                    &regressions,
                );
                println!(
                    "{:<13} {:>9} inputs, {} crashes (seed {seed})",
                    target.name,
                    outcome.iterations,
                    outcome.crashes.len()
                );
                for (input, message) in outcome.crashes {
                    failed = true;
                    let path = save(&dir.join("crashes"), target.name, &input)
                        .map(|p| p.display().to_string())
                        .unwrap_or_default();
                    println!("  panic: {message}\n  input: {path}");
                }
            }
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
