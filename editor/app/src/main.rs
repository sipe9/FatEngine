//! `fe-editor`: the FatEngine editor (see the crate docs in `lib.rs`).

fn main() {
    let args = match fe_editor::Args::parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("fe-editor: {e}\n\n{}", fe_editor::USAGE);
            std::process::exit(2);
        }
    };
    std::process::exit(match fe_editor::run(args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("fe-editor: {e}");
            1
        }
    });
}
