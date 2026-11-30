use std::fmt;
use std::path::{Path, PathBuf};

use fe_asset::Guid;

/// A cook failed.
#[derive(Debug)]
pub enum CookError {
    Io {
        path: PathBuf,
        error: std::io::Error,
    },
    Parse {
        path: PathBuf,
        error: String,
    },
    Invalid {
        path: PathBuf,
        message: String,
    },
    MissingStartupMap(String),
    /// The output directory holds files the cooker did not write (nothing was changed).
    OutputNotOwned(PathBuf),
    /// An asset that does not exist was requested.
    UnknownAsset(String),
    /// An asset declared a dependency on an asset that does not exist.
    UnknownDependency {
        asset: String,
        dependency: String,
    },
    /// A processor used a dependency it did not declare in `asset_dependencies`.
    UndeclaredDependency(String),
    /// A job names a processor this executor does not have.
    UnknownProcessor(String),
    /// Assets depend on each other in a cycle (full path, first == last).
    DependencyCycle(Vec<String>),
    DuplicateGuid {
        guid: Guid,
        first: String,
        second: String,
    },
    /// A processor resolved a GUID that is not one of the asset's resolvable references.
    UnresolvedReference(Guid),
    /// A worker process reported an error (or could not be started).
    Worker(String),
    /// A worker process died on this asset twice (D-023 crash isolation).
    WorkerCrashed {
        asset: String,
        detail: String,
    },
}

impl CookError {
    pub(crate) fn io(path: &Path, error: std::io::Error) -> CookError {
        CookError::Io {
            path: path.to_path_buf(),
            error,
        }
    }

    pub(crate) fn invalid(path: &Path, message: impl Into<String>) -> CookError {
        CookError::Invalid {
            path: path.to_path_buf(),
            message: message.into(),
        }
    }
}

impl fmt::Display for CookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CookError::Io { path, error } => write!(f, "{}: {error}", path.display()),
            CookError::Parse { path, error } => write!(f, "{}: {error}", path.display()),
            CookError::Invalid { path, message } => write!(f, "{}: {message}", path.display()),
            CookError::OutputNotOwned(path) => write!(
                f,
                "output directory {} is not empty and was not written by fe-cook; use an empty \
                 directory or a previous fe-cook output (nothing was changed)",
                path.display()
            ),
            CookError::MissingStartupMap(name) => {
                write!(f, "startup map '{name}' does not exist in Content/")
            }
            CookError::UnknownAsset(name) => write!(f, "unknown asset '{name}'"),
            CookError::UnknownDependency { asset, dependency } => {
                write!(f, "asset '{asset}' depends on unknown asset '{dependency}'")
            }
            CookError::UndeclaredDependency(name) => write!(
                f,
                "processor used asset '{name}' without declaring it in asset_dependencies"
            ),
            CookError::UnknownProcessor(id) => write!(f, "unknown processor '{id}'"),
            CookError::DependencyCycle(path) => {
                write!(f, "dependency cycle: {}", path.join(" -> "))
            }
            CookError::DuplicateGuid {
                guid,
                first,
                second,
            } => write!(f, "assets '{first}' and '{second}' share guid {guid}"),
            CookError::UnresolvedReference(guid) => {
                write!(f, "reference to {guid}, which is no asset")
            }
            CookError::Worker(message) => write!(f, "cook worker: {message}"),
            CookError::WorkerCrashed { asset, detail } => {
                write!(f, "cook worker crashed twice on '{asset}': {detail}")
            }
        }
    }
}

impl std::error::Error for CookError {}
