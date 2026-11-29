//! Output directory ownership: the cooker only ever deletes files it wrote itself.
//!
//! - The output directory must not overlap the inputs (project `Content/`, engine content) and
//!   must not be the project directory or one of its ancestors.
//! - A cook may write into a directory that does not exist, is empty, or is **cooker-owned**:
//!   it holds the ledger (`.fecook`, the list of files the last cook wrote) or, for output
//!   written before the ledger existed, a content manifest.
//! - After a successful cook, files listed by the previous ledger that are no longer outputs are
//!   deleted (removed assets). Files the cooker never wrote are left alone, whatever the cook
//!   database says, including on first and forced cooks.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use fe_asset::manifest::{self, ContentManifest};
use serde::{Deserialize, Serialize};

use crate::CookError;

/// Ledger file name inside the output directory (never staged: staging copies manifest files).
pub const LEDGER_FILE: &str = ".fecook";
const LEDGER_FORMAT: &str = "fe.cook.outputs";
const LEDGER_VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    format: String,
    version: u32,
    /// Output-relative paths (`/` separators) of every file the last cook wrote.
    files: BTreeSet<String>,
}

/// `path` made absolute with its existing prefix canonicalized (so `..`, symlinks and drive
/// letter case cannot hide an overlap).
fn normalize(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut existing = absolute.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(existing) {
            let mut out = canonical;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// Rejects output directories that overlap inputs. `inputs` must not contain or be inside the
/// output; `project_dir` must not be the output or inside it.
fn check_overlap(out_dir: &Path, project_dir: &Path, inputs: &[&Path]) -> Result<(), CookError> {
    let out = normalize(out_dir);
    let project = normalize(project_dir);
    if project.starts_with(&out) {
        return Err(CookError::invalid(
            out_dir,
            format!(
                "the output directory contains the project directory {}",
                project_dir.display()
            ),
        ));
    }
    for input in inputs {
        let input_n = normalize(input);
        if out.starts_with(&input_n) || input_n.starts_with(&out) {
            return Err(CookError::invalid(
                out_dir,
                format!(
                    "the output directory overlaps the input directory {}",
                    input.display()
                ),
            ));
        }
    }
    Ok(())
}

fn is_relative_inside(file: &str) -> bool {
    !file.is_empty()
        && !file.contains('\\')
        && Path::new(file)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Validates `out_dir` for a cook and returns the files a previous cook wrote there.
pub(crate) fn claim(
    out_dir: &Path,
    project_dir: &Path,
    inputs: &[&Path],
) -> Result<BTreeSet<String>, CookError> {
    check_overlap(out_dir, project_dir, inputs)?;
    if !out_dir.exists() {
        return Ok(BTreeSet::new());
    }
    if !out_dir.is_dir() {
        return Err(CookError::invalid(out_dir, "the output path is a file"));
    }
    let ledger_path = out_dir.join(LEDGER_FILE);
    if ledger_path.is_file() {
        let text =
            std::fs::read_to_string(&ledger_path).map_err(|e| CookError::io(&ledger_path, e))?;
        let ledger: Ledger = serde_json::from_str(&text).map_err(|e| CookError::Parse {
            path: ledger_path.clone(),
            error: e.to_string(),
        })?;
        if ledger.format != LEDGER_FORMAT || ledger.version != LEDGER_VERSION {
            return Err(CookError::invalid(
                &ledger_path,
                "unknown output ledger format",
            ));
        }
        if let Some(bad) = ledger.files.iter().find(|f| !is_relative_inside(f)) {
            return Err(CookError::invalid(
                &ledger_path,
                format!("ledger entry '{bad}' is not inside the output directory"),
            ));
        }
        return Ok(ledger.files);
    }
    let empty = std::fs::read_dir(out_dir)
        .map_err(|e| CookError::io(out_dir, e))?
        .next()
        .is_none();
    if empty {
        return Ok(BTreeSet::new());
    }
    // Output written before the ledger existed: the manifest lists what the cooker wrote.
    if let Ok(old) = ContentManifest::load(out_dir) {
        let mut files: BTreeSet<String> = old
            .assets
            .iter()
            .map(|a| a.file.clone())
            .filter(|f| is_relative_inside(f))
            .collect();
        files.insert(manifest::FILE_NAME.to_owned());
        return Ok(files);
    }
    Err(CookError::OutputNotOwned(out_dir.to_path_buf()))
}

/// Deletes files the previous cook wrote that are not outputs any more, and directories that
/// became empty because of it.
pub(crate) fn prune(
    out_dir: &Path,
    previous: &BTreeSet<String>,
    current: &BTreeSet<String>,
) -> Result<(), CookError> {
    for file in previous.difference(current) {
        let path = out_dir.join(file);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CookError::io(&path, e)),
        }
        let mut dir = path.parent();
        while let Some(d) = dir {
            if d == out_dir || !d.starts_with(out_dir) {
                break;
            }
            // Fails (and stops) as soon as a directory still has other files.
            if std::fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
    Ok(())
}

/// Records `files` as the cooker's outputs in `out_dir`.
pub(crate) fn write_ledger(out_dir: &Path, files: &BTreeSet<String>) -> Result<(), CookError> {
    let ledger = Ledger {
        format: LEDGER_FORMAT.to_owned(),
        version: LEDGER_VERSION,
        files: files.clone(),
    };
    let mut text = serde_json::to_string_pretty(&ledger).expect("ledger serialization");
    text.push('\n');
    let path = out_dir.join(LEDGER_FILE);
    std::fs::write(&path, text).map_err(|e| CookError::io(&path, e))
}
