//! The asset registry (asset-pipeline.md: asset model): every intermediate asset of the
//! project and the engine content mount, indexed by GUID, with its kind, logical name, path,
//! content hash, the GUIDs it references and its bulk sidecars.
//!
//! - **References are GUIDs.** Any GUID string inside an intermediate file (other than its own
//!   `guid`) is a reference (`fe_asset::AssetRef` serializes as one), so the registry finds
//!   references in every asset type without knowing its schema.
//! - **Incremental:** [`Registry::refresh`] re-reads only files whose size or modification
//!   time changed, and reports what was added, removed, moved (same GUID, new path) or modified.
//!   The editor drives it from a file watcher; the cooker builds one per cook.
//! - **Problems** (duplicate or nil GUIDs, unreadable headers, references to unknown GUIDs, bad
//!   bulk sidecars) are collected, not thrown, so tools can show all of them at once.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use fe_asset::Guid;
use serde::Serialize;

use crate::bulk::{self, BulkProblem, BulkRef};
use crate::hash::ContentHash;

/// A directory of intermediate assets and the logical-name prefix it is mounted at
/// (`""` for a project's `Content/`, `Engine/` for engine content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub prefix: String,
    pub dir: PathBuf,
}

/// One intermediate asset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub guid: Guid,
    /// The file's `format` header, e.g. `fe.map`.
    pub format: String,
    /// Logical name, e.g. `Maps/Boot` or `Engine/Shaders/Fill`.
    pub name: String,
    pub path: PathBuf,
    /// BLAKE3 of the intermediate file.
    pub hash: ContentHash,
    /// GUIDs this asset references, sorted, without duplicates.
    pub references: Vec<Guid>,
    pub bulk: Vec<BulkRef>,
}

/// Something wrong with the project's assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    DuplicateGuid {
        guid: Guid,
        paths: Vec<PathBuf>,
    },
    NilGuid {
        path: PathBuf,
    },
    Invalid {
        path: PathBuf,
        message: String,
    },
    UnresolvedReference {
        asset: String,
        guid: Guid,
    },
    MissingBulk {
        asset: String,
        file: String,
    },
    Bulk {
        asset: String,
        file: String,
        problem: BulkProblem,
    },
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Problem::DuplicateGuid { guid, paths } => {
                let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                write!(
                    f,
                    "guid {guid} is used by several assets: {}",
                    list.join(", ")
                )
            }
            Problem::NilGuid { path } => write!(f, "{}: guid must not be nil", path.display()),
            Problem::Invalid { path, message } => write!(f, "{}: {message}", path.display()),
            Problem::UnresolvedReference { asset, guid } => {
                write!(f, "'{asset}' references {guid}, which is no asset")
            }
            Problem::MissingBulk { asset, file } => {
                write!(f, "'{asset}': bulk sidecar '{file}' is missing")
            }
            Problem::Bulk {
                asset,
                file,
                problem,
            } => write!(f, "'{asset}': bulk sidecar '{file}' {problem}"),
        }
    }
}

/// What [`Registry::refresh`] found changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delta {
    pub added: Vec<Guid>,
    pub removed: Vec<Guid>,
    /// `(guid, old name, new name)`: the file moved or was renamed; references stay valid.
    pub moved: Vec<(Guid, String, String)>,
    pub modified: Vec<Guid>,
}

impl Delta {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
            && self.removed.is_empty()
            && self.moved.is_empty()
            && self.modified.is_empty()
    }
}

type Stamp = (u64, Option<SystemTime>);

#[derive(Debug, Clone)]
struct FileState {
    stamp: Stamp,
    parsed: Result<Entry, Problem>,
}

#[derive(Debug, Clone)]
struct BulkState {
    stamp: Stamp,
    result: Result<(), BulkProblem>,
}

/// The registry.
#[derive(Debug, Clone)]
pub struct Registry {
    mounts: Vec<Mount>,
    extensions: BTreeSet<String>,
    files: BTreeMap<PathBuf, FileState>,
    bulk_files: BTreeMap<(PathBuf, ContentHash), BulkState>,
    by_guid: BTreeMap<Guid, Vec<PathBuf>>,
    by_name: BTreeMap<String, Guid>,
    reads: usize,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn walk(dir: &Path, extensions: &BTreeSet<String>, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, extensions, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.contains(e))
        {
            out.push(path);
        }
    }
}

/// A hyphenated GUID string (36 characters), so content hashes and other hex never count.
fn as_guid(text: &str) -> Option<Guid> {
    (text.len() == 36 && text.as_bytes()[8] == b'-')
        .then(|| text.parse().ok())
        .flatten()
}

pub(crate) fn collect_references(value: &serde_json::Value, top: bool, out: &mut BTreeSet<Guid>) {
    match value {
        serde_json::Value::String(s) => {
            if let Some(g) = as_guid(s).filter(|g| !g.is_nil()) {
                out.insert(g);
            }
        }
        serde_json::Value::Array(items) => {
            items.iter().for_each(|v| collect_references(v, false, out))
        }
        serde_json::Value::Object(map) => {
            for (key, v) in map {
                // The asset's own identity and its sidecar list are not references.
                if top && (key == "guid" || key == "bulk") {
                    continue;
                }
                collect_references(v, false, out);
            }
        }
        _ => {}
    }
}

/// Parses an intermediate file's header, references and sidecars.
pub fn parse_entry(path: &Path, name: &str, bytes: &[u8]) -> Result<Entry, Problem> {
    let invalid = |message: String| Problem::Invalid {
        path: path.to_path_buf(),
        message,
    };
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| invalid(format!("not JSON: {e}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid("not a JSON object".into()))?;
    let format = object
        .get("format")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| invalid("no \"format\" header".into()))?
        .to_owned();
    let guid_text = object
        .get("guid")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| invalid("no \"guid\" header".into()))?;
    let guid: Guid = guid_text
        .parse()
        .map_err(|_| invalid(format!("\"guid\" is not a GUID: {guid_text}")))?;
    if guid.is_nil() {
        return Err(Problem::NilGuid {
            path: path.to_path_buf(),
        });
    }
    let bulk: Vec<BulkRef> = match object.get("bulk") {
        Some(list) => serde_json::from_value(list.clone())
            .map_err(|e| invalid(format!("\"bulk\" must be a list of {{file, hash}}: {e}")))?,
        None => Vec::new(),
    };
    let mut references = BTreeSet::new();
    collect_references(&value, true, &mut references);
    references.remove(&guid);
    Ok(Entry {
        guid,
        format,
        name: name.to_owned(),
        path: path.to_path_buf(),
        hash: ContentHash::of(bytes),
        references: references.into_iter().collect(),
        bulk,
    })
}

impl Registry {
    /// Scans `mounts` for intermediate files with the given extensions (without the dot).
    pub fn scan(mounts: Vec<Mount>, extensions: &[&str]) -> Registry {
        let mut registry = Registry {
            mounts,
            extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
            files: BTreeMap::new(),
            bulk_files: BTreeMap::new(),
            by_guid: BTreeMap::new(),
            by_name: BTreeMap::new(),
            reads: 0,
        };
        registry.refresh();
        registry
    }

    /// Intermediate files read since the registry was created (incremental refreshes read only
    /// changed files).
    pub fn reads(&self) -> usize {
        self.reads
    }

    fn logical_name(&self, path: &Path) -> Option<String> {
        self.mounts.iter().find_map(|m| {
            let rel = path.strip_prefix(&m.dir).ok()?;
            let stem = rel.with_extension("");
            let parts: Vec<String> = stem
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            Some(format!("{}{}", m.prefix, parts.join("/")))
        })
    }

    /// Re-reads changed files and reports the differences.
    pub fn refresh(&mut self) -> Delta {
        let before: BTreeMap<Guid, (String, ContentHash)> = self
            .entries()
            .map(|e| (e.guid, (e.name.clone(), e.hash)))
            .collect();
        let mut current = Vec::new();
        for mount in &self.mounts {
            walk(&mount.dir, &self.extensions, &mut current);
        }
        let current: BTreeSet<PathBuf> = current.into_iter().collect();
        self.files.retain(|path, _| current.contains(path));
        for path in &current {
            let Some(now) = stamp(path) else { continue };
            if self.files.get(path).is_some_and(|f| f.stamp == now) {
                continue;
            }
            let name = self.logical_name(path).unwrap_or_default();
            let parsed = match std::fs::read(path) {
                Ok(bytes) => parse_entry(path, &name, &bytes),
                Err(e) => Err(Problem::Invalid {
                    path: path.clone(),
                    message: e.to_string(),
                }),
            };
            self.reads += 1;
            self.files
                .insert(path.clone(), FileState { stamp: now, parsed });
        }

        self.by_guid.clear();
        self.by_name.clear();
        for (path, state) in &self.files {
            if let Ok(entry) = &state.parsed {
                self.by_guid
                    .entry(entry.guid)
                    .or_default()
                    .push(path.clone());
                self.by_name.insert(entry.name.clone(), entry.guid);
            }
        }
        self.refresh_bulk();

        let after: BTreeMap<Guid, (String, ContentHash)> = self
            .entries()
            .map(|e| (e.guid, (e.name.clone(), e.hash)))
            .collect();
        let mut delta = Delta::default();
        for (guid, (name, hash)) in &after {
            match before.get(guid) {
                None => delta.added.push(*guid),
                Some((old_name, old_hash)) => {
                    if old_name != name {
                        delta.moved.push((*guid, old_name.clone(), name.clone()));
                    } else if old_hash != hash {
                        delta.modified.push(*guid);
                    }
                }
            }
        }
        delta.removed = before
            .keys()
            .filter(|g| !after.contains_key(g))
            .copied()
            .collect();
        delta
    }

    fn refresh_bulk(&mut self) {
        let wanted: Vec<(PathBuf, ContentHash)> = self
            .entries()
            .flat_map(|e| {
                let dir = e.path.parent().map(Path::to_path_buf).unwrap_or_default();
                e.bulk.iter().map(move |b| (dir.join(&b.file), b.hash))
            })
            .collect();
        let keep: BTreeSet<(PathBuf, ContentHash)> = wanted.iter().cloned().collect();
        self.bulk_files.retain(|k, _| keep.contains(k));
        for (path, hash) in wanted {
            let Some(now) = stamp(&path) else {
                self.bulk_files.remove(&(path, hash));
                continue;
            };
            let key = (path.clone(), hash);
            if self.bulk_files.get(&key).is_some_and(|b| b.stamp == now) {
                continue;
            }
            let result = match std::fs::read(&path) {
                Ok(bytes) => bulk::verify(
                    &BulkRef {
                        file: String::new(),
                        hash,
                    },
                    &bytes,
                ),
                Err(_) => continue,
            };
            self.bulk_files
                .insert(key, BulkState { stamp: now, result });
        }
    }

    /// Every valid entry, in path order.
    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.files.values().filter_map(|f| f.parsed.as_ref().ok())
    }

    /// The asset with `guid` (the first, if the GUID is duplicated).
    pub fn get(&self, guid: Guid) -> Option<&Entry> {
        let path = self.by_guid.get(&guid)?.first()?;
        self.files.get(path)?.parsed.as_ref().ok()
    }

    /// The asset with logical name `name`.
    pub fn by_name(&self, name: &str) -> Option<&Entry> {
        self.get(*self.by_name.get(name)?)
    }

    /// Assets that reference `guid`.
    pub fn referencers(&self, guid: Guid) -> Vec<&Entry> {
        self.entries()
            .filter(|e| e.references.contains(&guid))
            .collect()
    }

    /// Everything wrong, in a stable order.
    pub fn problems(&self) -> Vec<Problem> {
        let mut out = Vec::new();
        for state in self.files.values() {
            if let Err(p) = &state.parsed {
                out.push(p.clone());
            }
        }
        for (guid, paths) in &self.by_guid {
            if paths.len() > 1 {
                out.push(Problem::DuplicateGuid {
                    guid: *guid,
                    paths: paths.clone(),
                });
            }
        }
        for entry in self.entries() {
            for guid in &entry.references {
                if !self.by_guid.contains_key(guid) {
                    out.push(Problem::UnresolvedReference {
                        asset: entry.name.clone(),
                        guid: *guid,
                    });
                }
            }
            let dir = entry
                .path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            for b in &entry.bulk {
                match self.bulk_files.get(&(dir.join(&b.file), b.hash)) {
                    None => out.push(Problem::MissingBulk {
                        asset: entry.name.clone(),
                        file: b.file.clone(),
                    }),
                    Some(BulkState {
                        result: Err(problem),
                        ..
                    }) => out.push(Problem::Bulk {
                        asset: entry.name.clone(),
                        file: b.file.clone(),
                        problem: problem.clone(),
                    }),
                    Some(_) => {}
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "11111111-1111-4111-8111-111111111111";
    const B: &str = "22222222-2222-4222-8222-222222222222";
    const C: &str = "33333333-3333-4333-8333-333333333333";

    fn asset(guid: &str, refs: &[&str]) -> String {
        let refs: Vec<String> = refs.iter().map(|r| format!("\"{r}\"")).collect();
        format!(
            "{{\n  \"format\": \"fe.test\",\n  \"schema_version\": 1,\n  \"guid\": \"{guid}\",\n  \"uses\": [{}]\n}}\n",
            refs.join(", ")
        )
    }

    fn registry(dir: &Path) -> Registry {
        Registry::scan(
            vec![Mount {
                prefix: String::new(),
                dir: dir.to_path_buf(),
            }],
            &["ftest"],
        )
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn references_resolve_by_guid_and_referencers_are_found() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), "Props/Rock.ftest", &asset(A, &[B]));
        write(dir.path(), "Materials/Stone.ftest", &asset(B, &[]));
        let r = registry(dir.path());
        assert_eq!(r.problems(), vec![]);
        let rock = r.by_name("Props/Rock").expect("rock");
        assert_eq!(rock.references, vec![B.parse::<Guid>().expect("guid")]);
        assert_eq!(
            r.get(B.parse().expect("guid")).expect("stone").name,
            "Materials/Stone"
        );
        let users: Vec<&str> = r
            .referencers(B.parse().expect("guid"))
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(users, ["Props/Rock"]);
    }

    #[test]
    fn refresh_reports_add_move_modify_remove_and_reads_only_changes() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), "Props/Rock.ftest", &asset(A, &[B]));
        write(dir.path(), "Materials/Stone.ftest", &asset(B, &[]));
        let mut r = registry(dir.path());
        assert_eq!(r.reads(), 2);
        assert!(r.refresh().is_empty());
        assert_eq!(r.reads(), 2, "unchanged files are not read again");

        // Move (rename + new folder): same GUID, the reference still resolves.
        std::fs::create_dir_all(dir.path().join("Library")).expect("dir");
        std::fs::rename(
            dir.path().join("Materials/Stone.ftest"),
            dir.path().join("Library/Granite.ftest"),
        )
        .expect("move");
        write(dir.path(), "Props/Pebble.ftest", &asset(C, &[B]));
        let delta = r.refresh();
        let b: Guid = B.parse().expect("guid");
        assert_eq!(
            delta.moved,
            vec![(
                b,
                "Materials/Stone".to_owned(),
                "Library/Granite".to_owned()
            )]
        );
        assert_eq!(delta.added, vec![C.parse::<Guid>().expect("guid")]);
        assert_eq!(r.problems(), vec![], "references survive the move");
        assert_eq!(r.reads(), 4);

        // Modify: content changes (also the size, so the stamp changes).
        write(dir.path(), "Props/Rock.ftest", &asset(A, &[B, C]));
        let delta = r.refresh();
        assert_eq!(delta.modified, vec![A.parse::<Guid>().expect("guid")]);

        // Remove the referenced asset: the references become problems.
        std::fs::remove_file(dir.path().join("Library/Granite.ftest")).expect("remove");
        let delta = r.refresh();
        assert_eq!(delta.removed, vec![b]);
        let problems = r.problems();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems
                .iter()
                .all(|p| matches!(p, Problem::UnresolvedReference { guid, .. } if *guid == b))
        );
    }

    #[test]
    fn duplicate_nil_and_invalid_assets_are_problems() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), "One.ftest", &asset(A, &[]));
        write(dir.path(), "Copy.ftest", &asset(A, &[]));
        write(dir.path(), "Nil.ftest", &asset(&Guid::NIL.to_string(), &[]));
        write(dir.path(), "Broken.ftest", "{ not json");
        write(dir.path(), "NoGuid.ftest", "{\"format\": \"fe.test\"}");
        let problems = registry(dir.path()).problems();
        assert!(
            problems
                .iter()
                .any(|p| matches!(p, Problem::DuplicateGuid { paths, .. } if paths.len() == 2))
        );
        assert!(
            problems
                .iter()
                .any(|p| matches!(p, Problem::NilGuid { .. }))
        );
        assert_eq!(
            problems
                .iter()
                .filter(|p| matches!(p, Problem::Invalid { .. }))
                .count(),
            2
        );
        let text: Vec<String> = problems.iter().map(ToString::to_string).collect();
        assert!(text.iter().any(|t| t.contains("several assets")));
    }

    #[test]
    fn content_hashes_and_own_guid_are_not_references() {
        let hash = ContentHash::of(b"x").to_hex();
        let text = format!(
            "{{\"format\": \"fe.test\", \"guid\": \"{A}\", \"digest\": \"{hash}\", \"simple\": \"22222222222242228222222222222222\", \"self\": \"{A}\"}}"
        );
        let e = parse_entry(Path::new("x.ftest"), "x", text.as_bytes()).expect("entry");
        assert!(e.references.is_empty(), "{:?}", e.references);
    }

    #[test]
    fn bulk_sidecars_are_checked() {
        let dir = tempfile::tempdir().expect("dir");
        let data = b"0123456789".repeat(100);
        std::fs::write(dir.path().join("Rock.ftest.bulk"), &data).expect("bulk");
        let entry = |hash: ContentHash| {
            format!(
                "{{\"format\": \"fe.test\", \"guid\": \"{A}\", \"bulk\": [{{\"file\": \"Rock.ftest.bulk\", \"hash\": \"{hash}\"}}]}}"
            )
        };
        write(dir.path(), "Rock.ftest", &entry(ContentHash::of(&data)));
        let mut r = registry(dir.path());
        assert_eq!(r.problems(), vec![]);

        std::fs::write(
            dir.path().join("Rock.ftest.bulk"),
            b"version https://git-lfs.github.com/spec/v1\noid sha256:1\nsize 1000\n",
        )
        .expect("pointer");
        r.refresh();
        assert!(matches!(
            r.problems().as_slice(),
            [Problem::Bulk {
                problem: BulkProblem::LfsPointer,
                ..
            }]
        ));

        std::fs::remove_file(dir.path().join("Rock.ftest.bulk")).expect("remove");
        r.refresh();
        assert!(matches!(
            r.problems().as_slice(),
            [Problem::MissingBulk { .. }]
        ));
    }
}
