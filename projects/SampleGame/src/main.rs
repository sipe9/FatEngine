//! SampleGame executable. The same `main` builds both the editor-standalone and the packaged
//! flavour; the `editor` feature decides which (docs/features/build-targets.md).

use std::process::ExitCode;

fn main() -> ExitCode {
    fe_game::run(
        sample_game::SampleGame::default(),
        fe_game::project!("SampleGame"),
    )
}
