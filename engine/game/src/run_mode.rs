//! Run modes (docs/features/build-targets.md).

/// How the game is running. PIE is added with the editor in M9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Editor build running as a standalone client: intermediate data, editor-build conveniences.
    EditorStandalone,
    /// Packaged build: runtime code only, staged cooked data next to the executable.
    Packaged,
}

impl RunMode {
    /// The run mode this binary was built for.
    pub const fn current() -> RunMode {
        if cfg!(feature = "editor") {
            RunMode::EditorStandalone
        } else {
            RunMode::Packaged
        }
    }

    /// Stable name used in logs and by the test tooling.
    pub const fn as_str(self) -> &'static str {
        match self {
            RunMode::EditorStandalone => "editor-standalone",
            RunMode::Packaged => "packaged",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_mode_follows_editor_feature() {
        let expected = if cfg!(feature = "editor") {
            RunMode::EditorStandalone
        } else {
            RunMode::Packaged
        };
        assert_eq!(RunMode::current(), expected);
    }
}
