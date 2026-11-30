//! Every target, a fixed number of mutations from a fixed seed (reproducible), plus the saved
//! regressions: part of `cargo test`, so `fe ci` fuzzes on every run.

use crate::{Budget, fuzz, load_dir, repo_fuzz_dir, save, targets};

const ITERATIONS: u64 = 400;
const SEED: u64 = 0x5EED_F022;

#[test]
fn no_target_panics() {
    let regressions_dir = repo_fuzz_dir().join("regressions");
    let mut failures = Vec::new();
    for target in targets::all() {
        let regressions = load_dir(&regressions_dir, target.name);
        let outcome = fuzz(&target, Budget::Iterations(ITERATIONS), SEED, &regressions);
        assert!(
            outcome.iterations >= ITERATIONS.min(1),
            "{}: no inputs ran",
            target.name
        );
        for (input, message) in outcome.crashes {
            let saved = save(&repo_fuzz_dir().join("crashes"), target.name, &input)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            failures.push(format!("{}: {message} (input {saved})", target.name));
        }
    }
    assert!(
        failures.is_empty(),
        "readers panicked:\n{}",
        failures.join("\n")
    );
}

#[test]
fn mutations_are_reproducible() {
    let mut a = crate::Rng(9);
    let mut b = crate::Rng(9);
    let seed = b"hello fuzzing world".to_vec();
    for _ in 0..100 {
        assert_eq!(
            crate::mutate(&mut a, &seed, &seed, 64),
            crate::mutate(&mut b, &seed, &seed, 64)
        );
    }
}
