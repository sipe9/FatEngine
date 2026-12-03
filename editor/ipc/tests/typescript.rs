//! The generated TypeScript of the messages is current.

use std::path::PathBuf;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn ipc_declarations_are_current() {
    let file = root().join(fe_editor_ipc::typescript::DECLARATIONS);
    let text = fe_editor_ipc::typescript::generate();
    if std::env::var_os("FE_UPDATE_SCHEMA").is_some() {
        std::fs::write(&file, &text).expect("write");
        return;
    }
    let current = std::fs::read_to_string(&file)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    assert!(
        current == text,
        "{} is stale: run `FE_UPDATE_SCHEMA=1 cargo test -p fe_editor_ipc --test typescript`",
        file.display()
    );
}
