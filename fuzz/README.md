# Fuzzing (tools/fuzz)

- `regressions/<target>/`: inputs that once crashed a reader, replayed by every fuzz run and by `cargo test -p fe_fuzz`.
- `crashes/<target>/`: new crashing inputs (not committed). Fix the reader, then move the input to `regressions/`.

Run `fe fuzz` (default 30 s per target) or `cargo run -p fe_fuzz --release -- run <target> --seconds N --seed S`.
