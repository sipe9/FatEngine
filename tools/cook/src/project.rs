//! Project file (`<Name>.fproject`, TOML).

use std::path::Path;

use fe_asset::Guid;
use serde::Deserialize;

use crate::CookError;

/// A parsed project file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProjectFile {
    pub project: ProjectSection,
}

/// The `[project]` section.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSection {
    pub name: String,
    pub guid: Guid,
    pub engine_version: String,
    /// Logical path of the startup map, e.g. `Maps/Boot`.
    pub startup_map: String,
}

impl ProjectFile {
    /// Loads `<project_dir>/<dir name>.fproject`.
    pub fn load(project_dir: &Path) -> Result<ProjectFile, CookError> {
        let dir_name = project_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path = project_dir.join(format!("{dir_name}.fproject"));
        let text = std::fs::read_to_string(&path).map_err(|e| CookError::io(&path, e))?;
        let file: ProjectFile = toml::from_str(&text).map_err(|e| CookError::Parse {
            path: path.clone(),
            error: e.to_string(),
        })?;
        if file.project.name != dir_name {
            return Err(CookError::invalid(
                &path,
                format!("project.name '{}' must match its folder", file.project.name),
            ));
        }
        Ok(file)
    }
}
