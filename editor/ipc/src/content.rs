//! The content browser's file operations under the project's content folder: new folders and
//! assets, rename, move, duplicate, references and delete. Names are content-relative with `/`
//! separators (`Maps/Boot.fmap`, `Maps/Caves`).
//!
//! - **Sidecars go along:** an asset's `bulk` files (`Helmet.fmesh.bulk`) move, copy and go
//!   with it; those named after the file (`<file>.<rest>`) are renamed with it, and its `bulk`
//!   list follows.
//! - **A `name` that follows the file name** (maps, fonts and shaders must match it) changes
//!   with a rename; a copy gets its own, and a fresh GUID.
//! - **Importer outputs** (the files a `.fimport` lists) belong to the importer: renaming,
//!   moving or deleting them here would break the next import, so it is refused. Copies are
//!   free.
//! - **Open documents** follow their files ([`EditorModel::relocate`]) and close when deleted;
//!   one with unsaved changes refuses the operation, so nothing unsaved is lost or orphaned.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_editor_model::{EditError, EditorModel, Node};

/// How files and folders are deleted: `delete_for_good`, or the host's recycle bin.
pub type TrashFn = dyn FnMut(&[PathBuf]) -> std::io::Result<()>;

/// Deletes files and folders for good or to the recycle bin; the host provides one.
pub struct Trash(pub Box<TrashFn>);

impl fmt::Debug for Trash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Trash")
    }
}

/// Without a host's trash: deleted for good.
pub fn delete_for_good(paths: &[PathBuf]) -> std::io::Result<()> {
    for p in paths {
        if p.is_dir() {
            std::fs::remove_dir_all(p)?;
        } else {
            std::fs::remove_file(p)?;
        }
    }
    Ok(())
}

fn failed(message: impl Into<String>) -> EditError {
    EditError::Failed(message.into())
}

fn io(file: &Path) -> impl Fn(std::io::Error) -> EditError + '_ {
    move |error| EditError::Io {
        file: file.to_path_buf(),
        error,
    }
}

/// The path of content-relative `name` under `root`, refusing names that leave it or that
/// Windows cannot store. `""` is the content folder itself.
pub fn resolve(root: &Path, name: &str) -> Result<PathBuf, EditError> {
    if name.is_empty() {
        return Ok(root.to_path_buf());
    }
    let mut path = root.to_path_buf();
    for part in name.split('/') {
        let bad = part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part.starts_with(' ')
            || part
                .chars()
                .any(|c| c.is_control() || "<>:\"\\|?*".contains(c));
        if bad {
            return Err(failed(format!("\"{name}\" is not a name a file can have")));
        }
        path.push(part);
    }
    Ok(path)
}

/// `path`'s name relative to `root`, with `/` separators.
pub fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn parent_name(name: &str) -> &str {
    name.rfind('/').map_or("", |i| &name[..i])
}

fn base_name(name: &str) -> &str {
    name.rfind('/').map_or(name, |i| &name[i + 1..])
}

fn join(folder: &str, base: &str) -> String {
    if folder.is_empty() {
        base.to_owned()
    } else {
        format!("{folder}/{base}")
    }
}

/// A file name's stem and extension (`Boot.fmap`: `Boot`, `fmap`).
fn split_ext(base: &str) -> (&str, &str) {
    base.rfind('.')
        .filter(|&i| i > 0)
        .map_or((base, ""), |i| (&base[..i], &base[i + 1..]))
}

/// Every folder under `root`, by name, sorted.
pub fn folders(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                let path = entry.path();
                out.push(relative(root, &path));
                walk(root, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// Every file under `dir`.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.extend(files_under(&path));
        } else {
            out.push(path);
        }
    }
    out
}

/// The files the project's imports made, by name, with the `.fimport` that lists each.
pub fn managed(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for file in files_under(root) {
        if file.extension().is_none_or(|e| e != "fimport") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let import = relative(root, &file);
        let assets = manifest
            .get("assets")
            .and_then(serde_json::Value::as_object);
        for asset in assets.into_iter().flat_map(|a| a.values()) {
            let listed = asset.get("files").and_then(serde_json::Value::as_array);
            for name in listed
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
            {
                out.insert(name.to_owned(), import.clone());
            }
        }
    }
    out
}

/// What a file operation works with: the content folder and the model.
#[derive(Debug)]
pub struct Content<'a> {
    pub root: &'a Path,
    pub model: &'a mut EditorModel,
}

impl Content<'_> {
    fn path(&self, name: &str) -> Result<PathBuf, EditError> {
        resolve(self.root, name)
    }

    fn existing(&self, name: &str) -> Result<PathBuf, EditError> {
        let path = self.path(name)?;
        if name.is_empty() || !path.exists() {
            return Err(failed(format!("{name} does not exist")));
        }
        Ok(path)
    }

    /// Refuses when `name` (a file, or a folder with what is inside) holds an importer's
    /// outputs or open documents with unsaved changes.
    fn check_free(&self, name: &str, path: &Path, what: &str) -> Result<(), EditError> {
        let inside = if path.is_dir() {
            files_under(path)
        } else {
            vec![path.to_path_buf()]
        };
        let managed = managed(self.root);
        for file in &inside {
            let n = relative(self.root, file);
            if let Some(import) = managed.get(&n) {
                return Err(failed(format!(
                    "Cannot {what} {name}: {n} is made by {import}, which owns it"
                )));
            }
            if let Some(doc) = self.model.find(file)
                && self.model.is_dirty(doc)?
            {
                return Err(failed(format!(
                    "Cannot {what} {name}: {n} has unsaved changes"
                )));
            }
        }
        Ok(())
    }

    /// Makes folder `name` (and its parents).
    pub fn create_folder(&mut self, name: &str) -> Result<(), EditError> {
        let path = self.path(name)?;
        if path.exists() {
            return Err(failed(format!("{name} already exists")));
        }
        std::fs::create_dir_all(&path).map_err(io(&path))
    }

    /// Writes asset `name` from `root`, with a fresh GUID and its `name` set from the file
    /// name, checked by its kind and saved canonically.
    pub fn new_asset(&mut self, name: &str, mut root: Node) -> Result<String, EditError> {
        let path = self.path(name)?;
        if path.exists() {
            return Err(failed(format!("{name} already exists")));
        }
        let (stem, _) = split_ext(base_name(name));
        let object = root
            .as_object_mut()
            .ok_or_else(|| failed("a new asset must be an object"))?;
        object.set("guid", Node::from(new_guid()?.to_string().as_str()));
        object.set("name", Node::from(stem));
        let doc = self.model.create(&path, root)?;
        let saved = self.model.save(doc);
        self.model.close(doc)?;
        saved?;
        Ok(name.to_owned())
    }

    /// Renames file or folder `name` to `to` (a whole name: the folder may differ too).
    pub fn rename(&mut self, name: &str, to: &str) -> Result<String, EditError> {
        let from = self.existing(name)?;
        let target = self.path(to)?;
        if to.is_empty() {
            return Err(failed("A name cannot be empty"));
        }
        if to == name {
            return Ok(to.to_owned());
        }
        // A rename that only changes case is still a rename on a case-blind disk.
        if target.exists() && !to.eq_ignore_ascii_case(name) {
            return Err(failed(format!("{to} already exists")));
        }
        self.check_free(name, &from, "rename")?;
        if from.is_dir() {
            if to.starts_with(&format!("{name}/")) {
                return Err(failed(format!("Cannot move {name} into itself")));
            }
            return self.move_folder(&from, &target).map(|()| to.to_owned());
        }
        let (_, ext) = split_ext(base_name(name));
        let (_, new_ext) = split_ext(base_name(to));
        if ext != new_ext {
            return Err(failed(format!("{to} must keep the extension .{ext}")));
        }
        self.move_file(&from, &target)?;
        Ok(to.to_owned())
    }

    /// Moves files and folders into `folder` ("" the top); returns their new names.
    pub fn move_into(&mut self, names: &[String], folder: &str) -> Result<Vec<String>, EditError> {
        let dir = self.path(folder)?;
        if !dir.is_dir() {
            return Err(failed(format!("{folder} is not a folder")));
        }
        let mut out = Vec::new();
        for name in names {
            let to = join(folder, base_name(name));
            if &to == name {
                out.push(to);
                continue;
            }
            if folder == name || folder.starts_with(&format!("{name}/")) {
                return Err(failed(format!("Cannot move {name} into itself")));
            }
            out.push(self.rename(name, &to)?);
        }
        Ok(out)
    }

    /// Moves a folder; the open documents inside follow.
    fn move_folder(&mut self, from: &Path, to: &Path) -> Result<(), EditError> {
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        std::fs::rename(from, to).map_err(io(from))?;
        for doc in self.model.documents() {
            let file = self.model.file(doc)?.to_path_buf();
            if let Ok(rest) = file.strip_prefix(from) {
                self.model.relocate(doc, to.join(rest))?;
            }
        }
        Ok(())
    }

    /// Moves (or renames) a file with its sidecars; a `name` that followed the old file name
    /// follows the new one. An open document follows.
    fn move_file(&mut self, from: &Path, to: &Path) -> Result<(), EditError> {
        let text = std::fs::read_to_string(from).map_err(io(from))?;
        let original = Node::parse(&text).map_err(|e| EditError::Parse {
            file: from.to_path_buf(),
            message: e.0,
        })?;
        let mut root = original.clone();
        let sidecars = retarget(&mut root, from, to);
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        if root == original {
            // The bytes as they were: only the place changes.
            std::fs::rename(from, to).map_err(io(from))?;
        } else {
            std::fs::write(to, root.to_canonical_text()).map_err(io(to))?;
            std::fs::remove_file(from).map_err(io(from))?;
        }
        for (a, b) in sidecars {
            if a.exists() {
                std::fs::rename(&a, &b).map_err(io(&a))?;
            }
        }
        if let Some(doc) = self.model.find(from) {
            self.model.relocate(doc, to)?;
        }
        Ok(())
    }

    /// Copies file `name` beside itself (`<stem> 2`, `<stem> 3`, ...) with a fresh GUID and
    /// its own sidecars; returns the copy's name.
    pub fn duplicate(&mut self, name: &str) -> Result<String, EditError> {
        let from = self.existing(name)?;
        if from.is_dir() {
            return Err(failed(format!(
                "{name} is a folder: only files are duplicated"
            )));
        }
        let (stem, ext) = split_ext(base_name(name));
        let folder = parent_name(name);
        let copy = (2..)
            .map(|i| join(folder, &format!("{stem} {i}.{ext}")))
            .find(|n| self.path(n).is_ok_and(|p| !p.exists()))
            .expect("some number is free");
        let to = self.path(&copy)?;
        let text = std::fs::read_to_string(&from).map_err(io(&from))?;
        let mut root = Node::parse(&text).map_err(|e| EditError::Parse {
            file: from.clone(),
            message: e.0,
        })?;
        let sidecars = retarget(&mut root, &from, &to);
        if let Some(object) = root.as_object_mut()
            && object.get("guid").is_some()
        {
            object.set("guid", Node::from(new_guid()?.to_string().as_str()));
        }
        std::fs::write(&to, root.to_canonical_text()).map_err(io(&to))?;
        for (a, b) in sidecars {
            if a.exists() {
                std::fs::copy(&a, &b).map_err(io(&a))?;
            }
        }
        Ok(copy)
    }

    /// The files that reference any of `names` (files, or folders with what is inside) by
    /// GUID, the named files themselves left out; by name, sorted.
    pub fn references(&self, names: &[String]) -> Result<Vec<String>, EditError> {
        let mut targets = Vec::new();
        for name in names {
            let path = self.existing(name)?;
            if path.is_dir() {
                targets.extend(files_under(&path));
            } else {
                targets.push(path);
            }
        }
        let guids: Vec<String> = targets
            .iter()
            .filter_map(|f| header_guid(f))
            .map(|g| g.to_string())
            .collect();
        if guids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for file in files_under(self.root) {
            if targets.contains(&file) || !self.model.can_open(&file) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            let own = header_guid(&file).map(|g| g.to_string());
            if guids
                .iter()
                .any(|g| Some(g) != own.as_ref() && text.contains(g.as_str()))
            {
                out.push(relative(self.root, &file));
            }
        }
        out.sort();
        Ok(out)
    }

    /// Deletes files (with their sidecars) and folders through `trash`; open documents among
    /// them close first.
    pub fn delete(&mut self, names: &[String], trash: &mut Trash) -> Result<(), EditError> {
        let mut paths = Vec::new();
        for name in names {
            let path = self.existing(name)?;
            self.check_free(name, &path, "delete")?;
            if path.is_file() {
                paths.extend(sidecars(&path));
            }
            paths.push(path);
        }
        for doc in self.model.documents() {
            let file = self.model.file(doc)?.to_path_buf();
            if paths.iter().any(|p| file == *p || file.starts_with(p)) {
                self.model.close(doc)?;
            }
        }
        (trash.0)(&paths).map_err(|error| EditError::Io {
            file: paths.first().cloned().unwrap_or_default(),
            error,
        })
    }
}

/// The sidecars `file`'s `bulk` list names, beside it.
fn sidecars(file: &Path) -> Vec<PathBuf> {
    let Ok(root) = std::fs::read_to_string(file).map(|t| Node::parse(&t)) else {
        return Vec::new();
    };
    let Ok(root) = root else {
        return Vec::new();
    };
    let dir = file.parent().unwrap_or(Path::new(""));
    bulk_files(&root)
        .into_iter()
        .map(|name| dir.join(name))
        .filter(|p| p.exists())
        .collect()
}

fn bulk_files(root: &Node) -> Vec<String> {
    root.child("bulk")
        .and_then(Node::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| b.child("file").and_then(Node::as_str).map(str::to_owned))
        .collect()
}

/// Points `root` (file `from`'s content) at its new place `to`: a `name` equal to the old
/// stem becomes the new stem, and sidecars named after the old file are renamed after the new
/// one. Returns each sidecar's old and new path.
fn retarget(root: &mut Node, from: &Path, to: &Path) -> Vec<(PathBuf, PathBuf)> {
    let base = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let stem = |p: &Path| {
        p.file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (old_base, new_base) = (base(from), base(to));
    let (old_stem, new_stem) = (stem(from), stem(to));
    let (from_dir, to_dir) = (
        from.parent().unwrap_or(Path::new("")),
        to.parent().unwrap_or(Path::new("")),
    );
    if root.child("name").and_then(Node::as_str) == Some(old_stem.as_str())
        && let Some(object) = root.as_object_mut()
    {
        object.set("name", Node::from(new_stem.as_str()));
    }
    let mut moves = Vec::new();
    for (i, file) in bulk_files(root).into_iter().enumerate() {
        let renamed = file
            .strip_prefix(&format!("{old_base}."))
            .map(|rest| format!("{new_base}.{rest}"));
        let new_name = renamed.clone().unwrap_or_else(|| file.clone());
        if renamed.is_some()
            && let Some(entry) = root
                .child_mut("bulk")
                .and_then(|b| b.child_mut(&i.to_string()))
                .and_then(|e| e.child_mut("file"))
        {
            *entry = Node::from(new_name.as_str());
        }
        let (a, b) = (from_dir.join(&file), to_dir.join(&new_name));
        if a != b {
            moves.push((a, b));
        }
    }
    moves
}

/// A file's `guid` header.
fn header_guid(file: &Path) -> Option<Guid> {
    let text = std::fs::read_to_string(file).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("guid")?.as_str()?.parse().ok()
}

fn new_guid() -> Result<Guid, EditError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| failed(format!("no random source for GUIDs: {e}")))?;
    Ok(Guid::from_random_bytes(bytes))
}
