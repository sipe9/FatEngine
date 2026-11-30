//! Data roots per run mode.
//!
//! - Editor-standalone: the project source directory (`Config/`, intermediate `Content/`).
//! - Packaged: only the staged directory next to the executable. A source directory is never
//!   consulted, so packaged builds cannot silently depend on the repo.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::{ProjectInfo, RunMode};

/// Content manifest written by the cooker into the staged `Content/` directory (the package
/// table of contents until `.fpak` arrives in M3).
pub const PACKAGED_CONTENT_MANIFEST: &str = fe_asset::manifest::FILE_NAME;

/// Where the running game reads its data from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataRoots {
    pub config_dir: PathBuf,
    pub content_dir: PathBuf,
    /// Project source directory (editor-standalone only; `None` in packaged builds).
    pub project_dir: Option<PathBuf>,
}

/// Data required by the run mode is missing or not allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataError {
    /// Editor-standalone without a known project directory.
    NoProjectDir,
    /// `--project` passed to a packaged build.
    ProjectDirNotAllowed,
    /// A required directory does not exist.
    MissingDir(PathBuf),
    /// The staged content manifest does not exist (content not packaged).
    MissingContentManifest(PathBuf),
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataError::NoProjectDir => {
                write!(f, "no project directory known; pass --project <DIR>")
            }
            DataError::ProjectDirNotAllowed => write!(
                f,
                "--project is not allowed in packaged builds (they read only staged data)"
            ),
            DataError::MissingDir(dir) => {
                write!(f, "required directory missing: {}", dir.display())
            }
            DataError::MissingContentManifest(path) => write!(
                f,
                "packaged content missing: no .fpak and no {} (run `fe package`)",
                path.display()
            ),
        }
    }
}

impl std::error::Error for DataError {}

/// Resolves the data roots for `mode`.
pub fn resolve(
    mode: RunMode,
    project: &ProjectInfo,
    project_dir_override: Option<&Path>,
    exe_dir: &Path,
) -> Result<DataRoots, DataError> {
    match mode {
        RunMode::EditorStandalone => {
            let base = project_dir_override
                .map(Path::to_path_buf)
                .or_else(|| project.source_dir.map(PathBuf::from))
                .ok_or(DataError::NoProjectDir)?;
            let roots = DataRoots {
                config_dir: base.join("Config"),
                content_dir: base.join("Content"),
                project_dir: Some(base),
            };
            require_dir(&roots.config_dir)?;
            require_dir(&roots.content_dir)?;
            Ok(roots)
        }
        RunMode::Packaged => {
            if project_dir_override.is_some() {
                return Err(DataError::ProjectDirNotAllowed);
            }
            let roots = DataRoots {
                config_dir: exe_dir.join("Config"),
                content_dir: exe_dir.join("Content"),
                project_dir: None,
            };
            require_dir(&roots.config_dir)?;
            // Containers, or loose cooked files under a manifest.
            let manifest = roots.content_dir.join(PACKAGED_CONTENT_MANIFEST);
            let has_paks = std::fs::read_dir(&roots.content_dir).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|e| {
                    e.path()
                        .extension()
                        .is_some_and(|x| x == fe_io::pak::EXTENSION)
                })
            });
            if !manifest.is_file() && !has_paks {
                return Err(DataError::MissingContentManifest(manifest));
            }
            Ok(roots)
        }
    }
}

fn require_dir(dir: &Path) -> Result<(), DataError> {
    if dir.is_dir() {
        Ok(())
    } else {
        Err(DataError::MissingDir(dir.to_path_buf()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const NO_SOURCE: ProjectInfo = ProjectInfo {
        name: "TestGame",
        source_dir: None,
    };

    fn project_tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("Config")).expect("config");
        fs::create_dir_all(dir.path().join("Content")).expect("content");
        dir
    }

    #[test]
    fn editor_uses_project_dir() {
        let tree = project_tree();
        let roots = resolve(
            RunMode::EditorStandalone,
            &NO_SOURCE,
            Some(tree.path()),
            Path::new("unused"),
        )
        .expect("resolves");
        assert_eq!(roots.content_dir, tree.path().join("Content"));
    }

    #[test]
    fn editor_without_project_dir_fails() {
        let err = resolve(RunMode::EditorStandalone, &NO_SOURCE, None, Path::new("x"))
            .expect_err("fails");
        assert_eq!(err, DataError::NoProjectDir);
    }

    #[test]
    fn packaged_requires_manifest_and_rejects_project_override() {
        let staged = project_tree();
        assert!(matches!(
            resolve(RunMode::Packaged, &NO_SOURCE, None, staged.path()),
            Err(DataError::MissingContentManifest(_))
        ));

        fs::write(
            staged
                .path()
                .join("Content")
                .join(PACKAGED_CONTENT_MANIFEST),
            "",
        )
        .expect("manifest");
        assert!(resolve(RunMode::Packaged, &NO_SOURCE, None, staged.path()).is_ok());
        assert_eq!(
            resolve(
                RunMode::Packaged,
                &NO_SOURCE,
                Some(staged.path()),
                staged.path()
            ),
            Err(DataError::ProjectDirNotAllowed)
        );
    }

    #[test]
    fn packaged_ignores_source_dir() {
        // Even if a ProjectInfo carried a source dir, packaged mode must not use it.
        let source = project_tree();
        let staged = tempfile::tempdir().expect("tempdir");
        let with_source = ProjectInfo {
            name: "TestGame",
            source_dir: Some(Box::leak(
                source
                    .path()
                    .to_string_lossy()
                    .into_owned()
                    .into_boxed_str(),
            )),
        };
        assert!(matches!(
            resolve(RunMode::Packaged, &with_source, None, staged.path()),
            Err(DataError::MissingDir(_))
        ));
    }
}
