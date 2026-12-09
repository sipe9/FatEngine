//! Cook planning, parallel execution, up-to-date checks and dependency tracking (D-022, D-023).
//!
//! A cook runs in two phases:
//! 1. **Plan** (sequential, cheap): every asset declares the assets it depends on (through the
//!    tracking context, or reused from the cook DB when none of its files changed). This builds
//!    a DAG; cycles are reported with their full path.
//! 2. **Execute** (parallel): the plan becomes a `JobGraph` on the engine job system
//!    (`fe_core::jobs`); each node decides reuse vs. cook and runs the processor. A unit of
//!    work is fully described by (asset name, processor, dependency keys), so a multi-process
//!    executor can slot in later.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;
use fe_core::jobs::{JobGraph, JobSystem, NodeId};

use crate::CookError;
use crate::db::{AssetRecord, CookDb, Dependency, DerivedRecord, OutputRecord};
use crate::hash::{ContentHash, KeyBuilder};

/// Turns one intermediate asset into its cooked form.
///
/// Contract: a pure function of what it reads through the [`CookContext`]. Never touch the file
/// system, environment, clock or randomness directly; untracked inputs break incremental cooks.
/// Processors run concurrently on several threads, hence `Sync`.
pub trait Processor: Sync {
    /// Stable identifier, e.g. `fe.map`.
    fn id(&self) -> &'static str;
    /// Bump whenever the processor's output for the same inputs changes.
    fn version(&self) -> u32;
    /// Version of the cooked format the processor writes (from `fe_asset`).
    fn format_version(&self) -> u32;
    /// Intermediate file extension handled by this processor (without the dot).
    fn source_extension(&self) -> &'static str;
    /// Cooked file extension (without the dot).
    fn cooked_extension(&self) -> &'static str;
    /// Kind recorded in the content manifest.
    fn kind(&self) -> AssetKind;
    /// Declares the assets `name` depends on. Must be cheap; reads go through `ctx` (tracked).
    fn asset_dependencies(
        &self,
        _ctx: &mut CookContext<'_>,
        _name: &str,
    ) -> Result<Vec<String>, CookError> {
        Ok(Vec::new())
    }
    /// Identity of an external tool this processor runs (recorded with
    /// [`CookContext::depend_on_tool`]); `None` if the tool is unknown or unavailable.
    fn tool_version(&self, _tool: &str) -> Option<String> {
        None
    }
    /// Cooks the asset with logical name `name` (e.g. `Maps/Boot`). Declared dependencies are
    /// already cooked; their keys are available through [`CookContext::depend_on_asset`].
    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError>;
}

/// The output of a processor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookedAsset {
    pub guid: Guid,
    pub bytes: Vec<u8>,
    /// Assets generated along with this one (e.g. the textures a material stack bakes).
    pub derived: Vec<DerivedAsset>,
}

/// An asset a processor generates from its source besides the main output. It is a regular
/// cooked asset (its own manifest entry, file and GUID), so the runtime loads and streams it
/// like any other; only the cooker knows where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedAsset {
    /// Names it within its source: lowercase letters, digits and `_`. Its logical name is
    /// `<source name>~<suffix>` and its GUID [`derived_guid`]`(source guid, suffix)`, so both
    /// stay the same from cook to cook and references to it survive recooks.
    pub suffix: String,
    pub kind: AssetKind,
    /// Cooked file extension (without the dot).
    pub extension: String,
    pub bytes: Vec<u8>,
}

/// Separates a source's logical name from a derived asset's suffix (reserved in source names).
pub const DERIVED_SEPARATOR: char = '~';

/// The GUID of the asset derived from `source` under `suffix`: a name-based GUID (RFC 9562
/// version 8 layout over BLAKE3), stable across cooks and machines.
pub fn derived_guid(source: Guid, suffix: &str) -> Guid {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"fe.cook.derived/");
    hasher.update(source.as_bytes());
    hasher.update(suffix.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    bytes[6] = (bytes[6] & 0x0F) | 0x80; // version 8
    bytes[8] = (bytes[8] & 0x3F) | 0x80; // RFC variant
    Guid::from_bytes(bytes)
}

/// The logical name of the asset derived from source `name` under `suffix`.
pub fn derived_name(name: &str, suffix: &str) -> String {
    format!("{name}{DERIVED_SEPARATOR}{suffix}")
}

fn valid_suffix(suffix: &str) -> bool {
    !suffix.is_empty()
        && suffix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// What happened to an asset in a cook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Cooked,
    UpToDate,
}

/// Where cooked bytes go. Safe to use from several worker threads.
#[derive(Debug)]
pub(crate) enum Sink {
    Dir(PathBuf),
    Memory(Mutex<BTreeMap<String, Vec<u8>>>),
}

impl Sink {
    fn write(&self, file: &str, bytes: Vec<u8>) -> Result<(), CookError> {
        match self {
            Sink::Dir(dir) => {
                let path = dir.join(file);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| CookError::io(parent, e))?;
                }
                std::fs::write(&path, bytes).map_err(|e| CookError::io(&path, e))
            }
            Sink::Memory(files) => {
                lock(files).insert(file.to_owned(), bytes);
                Ok(())
            }
        }
    }

    fn hash_of(&self, file: &str) -> Option<ContentHash> {
        match self {
            Sink::Dir(dir) => std::fs::read(dir.join(file))
                .ok()
                .map(|b| ContentHash::of(&b)),
            Sink::Memory(files) => lock(files).get(file).map(|b| ContentHash::of(b)),
        }
    }

    pub(crate) fn take(&self, file: &str) -> Option<Vec<u8>> {
        match self {
            Sink::Dir(dir) => std::fs::read(dir.join(file)).ok(),
            Sink::Memory(files) => lock(files).remove(file),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A worker panicking is a bug; the data is still structurally valid, so keep going.
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One planned asset.
#[derive(Debug)]
struct Node {
    name: String,
    processor: usize,
    /// Indices of the nodes this one depends on.
    deps: Vec<usize>,
    /// None of the files recorded in the previous cook changed.
    files_unchanged: bool,
}

/// Cook results per asset name.
pub(crate) type Results = BTreeMap<String, (AssetRecord, Outcome)>;

/// One cook run over a project.
pub(crate) struct Session<'p> {
    input: LocalInput,
    platform: String,
    config: String,
    processors: &'p [&'p dyn Processor],
    /// Logical name -> index into `processors`.
    sources: BTreeMap<String, usize>,
    old: Option<CookDb>,
    pub(crate) sink: Sink,
    /// Every intermediate asset by GUID (resolves references).
    registry: crate::registry::Registry,
    /// Worker processes (the process executor); `None`: jobs run on the cook's threads.
    workers: Option<std::sync::Arc<crate::executor::WorkerPool>>,
}

impl<'p> Session<'p> {
    /// Runs jobs in worker processes (D-023 process executor).
    pub(crate) fn use_workers(
        &mut self,
        exe: &Path,
    ) -> std::sync::Arc<crate::executor::WorkerPool> {
        let pool = std::sync::Arc::new(crate::executor::WorkerPool::new(exe, &self.input));
        self.workers = Some(std::sync::Arc::clone(&pool));
        pool
    }
    pub(crate) fn new(
        project_dir: &Path,
        engine_content: Option<&Path>,
        platform: &str,
        config: &str,
        processors: &'p [&'p dyn Processor],
        old: Option<CookDb>,
        sink: Sink,
    ) -> Result<Session<'p>, CookError> {
        Session::open(
            project_dir,
            engine_content,
            platform,
            config,
            processors,
            old,
            sink,
            true,
        )
    }

    /// A session for reading one source as the cook would (the editor's thumbnails), which
    /// does not refuse duplicate or nil GUIDs elsewhere in the project: a reference to one of
    /// them resolves to either, where a cook refuses to start.
    pub(crate) fn lenient(
        project_dir: &Path,
        engine_content: Option<&Path>,
        processors: &'p [&'p dyn Processor],
    ) -> Result<Session<'p>, CookError> {
        Session::open(
            project_dir,
            engine_content,
            "Win64",
            "editor",
            processors,
            None,
            Sink::Memory(std::sync::Mutex::new(BTreeMap::new())),
            false,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "new and lenient name them")]
    fn open(
        project_dir: &Path,
        engine_content: Option<&Path>,
        platform: &str,
        config: &str,
        processors: &'p [&'p dyn Processor],
        old: Option<CookDb>,
        sink: Sink,
        strict: bool,
    ) -> Result<Session<'p>, CookError> {
        let content_dir = project_dir.join("Content");
        let reserved = content_dir.join(crate::ENGINE_MOUNT.trim_end_matches('/'));
        if reserved.exists() {
            return Err(CookError::invalid(
                &reserved,
                "Content/Engine is reserved for the engine content mount",
            ));
        }
        let mut roots = vec![(content_dir, String::new())];
        if let Some(engine) = engine_content {
            roots.push((engine.to_path_buf(), crate::ENGINE_MOUNT.to_owned()));
        }
        let mounts = roots
            .iter()
            .map(|(dir, prefix)| crate::registry::Mount {
                prefix: prefix.clone(),
                dir: dir.clone(),
            })
            .collect();
        let extensions: Vec<&str> = processors.iter().map(|p| p.source_extension()).collect();
        let registry = crate::registry::Registry::scan(mounts, &extensions);
        // Ambiguous identities make every reference to them meaningless: refuse to cook.
        for problem in registry.problems().into_iter().filter(|_| strict) {
            match problem {
                crate::registry::Problem::DuplicateGuid { guid, paths } => {
                    return Err(CookError::DuplicateGuid {
                        guid,
                        first: paths[0].display().to_string(),
                        second: paths[1].display().to_string(),
                    });
                }
                crate::registry::Problem::NilGuid { path } => {
                    return Err(CookError::invalid(&path, "guid must not be nil"));
                }
                _ => {}
            }
        }
        let mut sources = BTreeMap::new();
        for (index, processor) in processors.iter().enumerate() {
            for (root, prefix) in &roots {
                for path in crate::find_sources(root, processor.source_extension())? {
                    let name = format!("{prefix}{}", crate::logical_name(root, &path)?);
                    if name.contains(DERIVED_SEPARATOR) {
                        return Err(CookError::invalid(
                            &path,
                            format!(
                                "'{DERIVED_SEPARATOR}' in an asset name is reserved for derived assets"
                            ),
                        ));
                    }
                    if let Some(other) = sources.insert(name.clone(), index) {
                        return Err(CookError::invalid(
                            &path,
                            format!(
                                "logical name '{name}' is also used by a '{}' asset",
                                processors[other].source_extension()
                            ),
                        ));
                    }
                }
            }
        }
        Ok(Session {
            input: LocalInput {
                project_dir: project_dir.to_path_buf(),
                engine_content: engine_content.map(Path::to_path_buf),
            },
            platform: platform.to_owned(),
            config: config.to_owned(),
            processors,
            sources,
            old,
            sink,
            registry,
            workers: None,
        })
    }

    /// GUID → logical name of every asset `name` references (what its processor may resolve),
    /// and through a referenced material or material instance, what that references in turn:
    /// a stack bakes the textures of the materials its layers use, and an instance those of
    /// its parent's stack.
    fn refs_of(&self, name: &str) -> BTreeMap<Guid, String> {
        let Some(entry) = self.registry.by_name(name) else {
            return BTreeMap::new();
        };
        self.refs_through(entry.references.clone())
    }

    /// GUID → logical name of the assets `roots` names, and transitively what referenced
    /// materials and material instances reference (see [`Session::refs_of`]).
    fn refs_through(&self, roots: Vec<Guid>) -> BTreeMap<Guid, String> {
        let mut refs = BTreeMap::new();
        let mut pending = roots;
        while let Some(guid) = pending.pop() {
            let Some(e) = self.registry.get(guid) else {
                continue;
            };
            if refs.insert(guid, e.name.clone()).is_some() {
                continue;
            }
            if matches!(
                e.format.as_str(),
                crate::imported::MATERIAL_FORMAT | crate::imported::MATERIAL_INSTANCE_FORMAT
            ) {
                pending.extend(e.references.iter().copied());
            }
        }
        refs
    }

    /// The logical name of the cookable asset with `guid`, if there is one.
    pub(crate) fn name_of(&self, guid: Guid) -> Option<String> {
        self.registry
            .get(guid)
            .map(|e| e.name.clone())
            .filter(|name| self.sources.contains_key(name))
    }

    pub(crate) fn source_names(&self) -> Vec<String> {
        self.sources.keys().cloned().collect()
    }

    pub(crate) fn source_kinds(&self) -> Vec<(String, AssetKind)> {
        self.sources
            .iter()
            .map(|(name, &index)| (name.clone(), self.processors[index].kind()))
            .collect()
    }

    fn context_for(&self, name: &str) -> CookContext<'_> {
        self.context_with(self.refs_of(name))
    }

    fn context_with(&self, refs: BTreeMap<Guid, String>) -> CookContext<'_> {
        CookContext {
            input: &self.input,
            platform: self.platform.clone(),
            config: self.config.clone(),
            declared: BTreeMap::new(),
            deps: Vec::new(),
            refs,
        }
    }

    /// A context for a source that is not (or not as it stands) on disk, such as an editor
    /// document with unsaved changes: it may resolve what `value` references.
    pub(crate) fn context_for_value(&self, value: &serde_json::Value) -> CookContext<'_> {
        let mut roots = std::collections::BTreeSet::new();
        crate::registry::collect_references(value, true, &mut roots);
        self.context_with(self.refs_through(roots.into_iter().collect()))
    }

    fn old_record(&self, name: &str) -> Option<&AssetRecord> {
        self.old.as_ref().and_then(|db| db.assets.get(name))
    }

    fn same_processor(record: &AssetRecord, processor: &dyn Processor) -> bool {
        record.processor == processor.id()
            && record.processor_version == processor.version()
            && record.format_version == processor.format_version()
    }

    /// Phase 1: plans `roots` and everything they transitively depend on, in dependency order.
    fn plan(&self, roots: &[String]) -> Result<Vec<Node>, CookError> {
        fe_core::profile_scope!("cook plan");
        let mut file_hashes: HashMap<String, Option<ContentHash>> = HashMap::new();
        let mut declared: BTreeMap<String, (usize, Vec<String>, bool)> = BTreeMap::new();
        let mut queue: VecDeque<String> = roots.iter().cloned().collect();

        while let Some(name) = queue.pop_front() {
            if declared.contains_key(&name) {
                continue;
            }
            let Some(&index) = self.sources.get(&name) else {
                return Err(CookError::UnknownAsset(name));
            };
            let processor = self.processors[index];
            let reusable_scan = self.old_record(&name).filter(|record| {
                Self::same_processor(record, processor)
                    && record.deps.iter().all(|dep| match dep {
                        Dependency::File { path, hash } => {
                            *file_hashes.entry(path.clone()).or_insert_with(|| {
                                self.input.read(path).ok().map(|b| ContentHash::of(&b))
                            }) == Some(*hash)
                        }
                        // A dependency that no longer exists under its recorded name (renamed or
                        // moved: references are GUIDs) means declaring again resolves it anew.
                        Dependency::Asset { name, .. } => self.sources.contains_key(name),
                        Dependency::Tool { name, version } => {
                            processor.tool_version(name).as_deref() == Some(version.as_str())
                        }
                    })
            });
            let (deps, files_unchanged) = match reusable_scan {
                Some(record) => (
                    record
                        .deps
                        .iter()
                        .filter_map(|d| match d {
                            Dependency::Asset { name, .. } => Some(name.clone()),
                            Dependency::File { .. } | Dependency::Tool { .. } => None,
                        })
                        .collect(),
                    true,
                ),
                None => {
                    let mut ctx = self.context_for(&name);
                    (processor.asset_dependencies(&mut ctx, &name)?, false)
                }
            };
            let mut deps: Vec<String> = deps;
            deps.sort();
            deps.dedup();
            for dep in &deps {
                if !self.sources.contains_key(dep) {
                    return Err(CookError::UnknownDependency {
                        asset: name.clone(),
                        dependency: dep.clone(),
                    });
                }
                queue.push_back(dep.clone());
            }
            declared.insert(name, (index, deps, files_unchanged));
        }

        // Index nodes and check for cycles (DFS, reporting the full cycle path).
        let names: Vec<String> = declared.keys().cloned().collect();
        let index_of: HashMap<&str, usize> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i))
            .collect();
        let nodes: Vec<Node> = names
            .iter()
            .map(|name| {
                let (processor, deps, files_unchanged) = &declared[name];
                Node {
                    name: name.clone(),
                    processor: *processor,
                    deps: deps.iter().map(|d| index_of[d.as_str()]).collect(),
                    files_unchanged: *files_unchanged,
                }
            })
            .collect();
        check_cycles(&nodes)?;
        Ok(nodes)
    }

    /// Plans and executes `roots` (and their dependencies) as a [`JobGraph`] on the engine job
    /// system with up to `jobs` workers.
    pub(crate) fn run(&self, roots: &[String], jobs: usize) -> Result<Results, CookError> {
        let nodes = self.plan(roots)?;
        let system = JobSystem::new(jobs.clamp(1, nodes.len().max(1)));
        let keys: Vec<OnceLock<ContentHash>> = nodes.iter().map(|_| OnceLock::new()).collect();
        let results = Mutex::new(Results::new());
        let errors = Mutex::new(Vec::<(String, CookError)>::new());
        let failed = AtomicBool::new(false);

        let mut graph = JobGraph::new();
        let mut ids: Vec<Option<NodeId>> = vec![None; nodes.len()];
        for index in topological_order(&nodes) {
            let deps: Vec<NodeId> = nodes[index].deps.iter().filter_map(|&d| ids[d]).collect();
            let (nodes, keys, results, errors, failed) =
                (&nodes, &keys, &results, &errors, &failed);
            ids[index] = Some(graph.add(&deps, move || {
                // After a failure no new assets start (dependents of a failed asset could not
                // run anyway: they lack its key).
                if failed.load(Ordering::Acquire) {
                    return;
                }
                let node = &nodes[index];
                let dep_keys: Option<BTreeMap<String, ContentHash>> = node
                    .deps
                    .iter()
                    .map(|&d| keys[d].get().map(|k| (nodes[d].name.clone(), *k)))
                    .collect();
                let Some(dep_keys) = dep_keys else {
                    return;
                };
                match self.process(node, dep_keys) {
                    Ok((record, outcome)) => {
                        let _ = keys[index].set(record.key);
                        lock(results).insert(node.name.clone(), (record, outcome));
                    }
                    Err(e) => {
                        failed.store(true, Ordering::Release);
                        lock(errors).push((node.name.clone(), e));
                    }
                }
            }));
        }
        graph.run(&system);

        let mut errors = errors.into_inner().unwrap_or_else(PoisonError::into_inner);
        if !errors.is_empty() {
            // Deterministic error reporting regardless of thread timing.
            errors.sort_by(|a, b| a.0.cmp(&b.0));
            return Err(errors.swap_remove(0).1);
        }
        Ok(results.into_inner().unwrap_or_else(PoisonError::into_inner))
    }

    /// Phase 2 for one asset: reuse the previous result or cook.
    fn process(
        &self,
        node: &Node,
        dep_keys: BTreeMap<String, ContentHash>,
    ) -> Result<(AssetRecord, Outcome), CookError> {
        fe_core::profile_scope!("cook asset", node.name);
        let processor = self.processors[node.processor];
        if node.files_unchanged
            && let Some(old) = self.old_record(&node.name)
        {
            let deps_unchanged = old.deps.iter().all(|d| match d {
                Dependency::Asset { name, key } => dep_keys.get(name) == Some(key),
                Dependency::File { .. } | Dependency::Tool { .. } => true, // checked in planning
            });
            let outputs_intact = std::iter::once(&old.output)
                .chain(old.derived.iter().map(|d| &d.output))
                .all(|output| self.sink.hash_of(&output.file) == Some(output.hash));
            if deps_unchanged && outputs_intact {
                return Ok((old.clone(), Outcome::UpToDate));
            }
        }

        // Local thread executor. A process or remote executor sends the same job elsewhere and
        // gets the same JobResult back (D-023).
        let job = CookJob {
            name: node.name.clone(),
            processor: processor.id().to_owned(),
            platform: self.platform.clone(),
            config: self.config.clone(),
            dep_keys,
            refs: self.refs_of(&node.name),
        };
        let result = match &self.workers {
            Some(pool) => pool.run(&job)?,
            None => execute_job(&job, self.processors, &self.input)?,
        };
        self.sink.write(&result.record.output.file, result.bytes)?;
        for (record, bytes) in result.record.derived.iter().zip(result.derived) {
            self.sink.write(&record.output.file, bytes)?;
        }
        Ok((result.record, Outcome::Cooked))
    }
}

/// Node indices ordered so that every node comes after its dependencies (the graph is
/// acyclic; `check_cycles` ran during planning).
fn topological_order(nodes: &[Node]) -> Vec<usize> {
    fn visit(i: usize, nodes: &[Node], seen: &mut [bool], order: &mut Vec<usize>) {
        if seen[i] {
            return;
        }
        seen[i] = true;
        for &dep in &nodes[i].deps {
            visit(dep, nodes, seen, order);
        }
        order.push(i);
    }
    let mut seen = vec![false; nodes.len()];
    let mut order = Vec::with_capacity(nodes.len());
    for i in 0..nodes.len() {
        visit(i, nodes, &mut seen, &mut order);
    }
    order
}

fn check_cycles(nodes: &[Node]) -> Result<(), CookError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        New,
        Active,
        Done,
    }
    fn visit(
        i: usize,
        nodes: &[Node],
        marks: &mut [Mark],
        path: &mut Vec<usize>,
    ) -> Result<(), CookError> {
        match marks[i] {
            Mark::Done => return Ok(()),
            Mark::Active => {
                let start = path.iter().position(|&p| p == i).unwrap_or(0);
                let mut cycle: Vec<String> = path[start..]
                    .iter()
                    .map(|&p| nodes[p].name.clone())
                    .collect();
                cycle.push(nodes[i].name.clone());
                return Err(CookError::DependencyCycle(cycle));
            }
            Mark::New => {}
        }
        marks[i] = Mark::Active;
        path.push(i);
        for &dep in &nodes[i].deps {
            visit(dep, nodes, marks, path)?;
        }
        path.pop();
        marks[i] = Mark::Done;
        Ok(())
    }
    let mut marks = vec![Mark::New; nodes.len()];
    for i in 0..nodes.len() {
        visit(i, nodes, &mut marks, &mut Vec::new())?;
    }
    Ok(())
}

/// Where a cook reads project files from. The local implementation reads the project
/// directory; a remote/distributed worker (D-023) fetches files from the coordinator or a
/// content-addressed store instead. Processors never see the difference.
pub trait InputSource: Sync {
    /// Reads a project-relative file (`/` separators, already validated).
    fn read(&self, project_relative: &str) -> std::io::Result<Vec<u8>>;
    /// Absolute or descriptive location, for error messages only.
    fn describe(&self, project_relative: &str) -> PathBuf;
}

/// Reads from a project directory on the local file system, plus the engine content mount
/// (`Engine/...`) if one is configured.
#[derive(Debug, Clone)]
pub struct LocalInput {
    pub project_dir: PathBuf,
    pub engine_content: Option<PathBuf>,
}

impl LocalInput {
    fn resolve(&self, project_relative: &str) -> Option<PathBuf> {
        match project_relative.strip_prefix(crate::ENGINE_MOUNT) {
            Some(rest) => self.engine_content.as_ref().map(|dir| dir.join(rest)),
            None => Some(self.project_dir.join(project_relative)),
        }
    }
}

impl InputSource for LocalInput {
    fn read(&self, project_relative: &str) -> std::io::Result<Vec<u8>> {
        match self.resolve(project_relative) {
            Some(path) => std::fs::read(path),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no engine content mounted for this cook",
            )),
        }
    }

    fn describe(&self, project_relative: &str) -> PathBuf {
        self.resolve(project_relative)
            .unwrap_or_else(|| PathBuf::from(project_relative))
    }
}

/// A self-contained unit of cook work: everything an executor (thread, process or remote
/// machine) needs besides the processor registry and an [`InputSource`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CookJob {
    pub name: String,
    pub processor: String,
    pub platform: String,
    pub config: String,
    /// Keys of the declared dependencies, all already cooked.
    pub dep_keys: BTreeMap<String, ContentHash>,
    /// GUID → logical name of the assets this one references (from the registry), so
    /// processors can resolve `AssetRef`s on any executor.
    #[serde(default)]
    pub refs: BTreeMap<Guid, String>,
}

/// The result of a [`CookJob`]: the record (dependencies, key, output hashes) and the outputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobResult {
    pub record: AssetRecord,
    pub bytes: Vec<u8>,
    /// The derived outputs, in the order of `record.derived`.
    pub derived: Vec<Vec<u8>>,
}

/// Runs one job. This is the whole of what a worker process or remote machine executes.
pub fn execute_job(
    job: &CookJob,
    processors: &[&dyn Processor],
    input: &dyn InputSource,
) -> Result<JobResult, CookError> {
    let processor = processors
        .iter()
        .find(|p| p.id() == job.processor)
        .ok_or_else(|| CookError::UnknownProcessor(job.processor.clone()))?;
    let mut ctx = CookContext {
        input,
        platform: job.platform.clone(),
        config: job.config.clone(),
        declared: job.dep_keys.clone(),
        deps: Vec::new(),
        refs: job.refs.clone(),
    };
    // Re-declare dependencies so the files read while doing so are tracked for this cook.
    processor.asset_dependencies(&mut ctx, &job.name)?;
    let cooked = processor.cook(&mut ctx, &job.name)?;
    let mut deps = ctx.deps;
    deps.sort();
    deps.dedup();

    let mut key = KeyBuilder::new("fe.cook.asset");
    key.field("processor", processor.id().as_bytes())
        .field("processor_version", &processor.version().to_le_bytes())
        .field("format_version", &processor.format_version().to_le_bytes())
        .field("platform", job.platform.as_bytes())
        .field("config", job.config.as_bytes())
        .field("name", job.name.as_bytes());
    for dep in &deps {
        match dep {
            Dependency::File { path, hash } => key
                .field("file", path.as_bytes())
                .field("hash", hash.as_bytes()),
            Dependency::Asset { name, key: k } => key
                .field("asset", name.as_bytes())
                .field("key", k.as_bytes()),
            Dependency::Tool { name, version } => key
                .field("tool", name.as_bytes())
                .field("version", version.as_bytes()),
        };
    }

    let mut derived_records = Vec::with_capacity(cooked.derived.len());
    let mut derived_bytes = Vec::with_capacity(cooked.derived.len());
    for derived in cooked.derived {
        if !valid_suffix(&derived.suffix) {
            return Err(CookError::invalid(
                &ctx.input
                    .describe(&crate::source_path(&job.name, processor.source_extension())),
                format!(
                    "derived asset suffix '{}' must be lowercase letters, digits and '_'",
                    derived.suffix
                ),
            ));
        }
        if derived_records
            .iter()
            .any(|r: &DerivedRecord| r.suffix == derived.suffix)
        {
            return Err(CookError::invalid(
                &ctx.input
                    .describe(&crate::source_path(&job.name, processor.source_extension())),
                format!("two derived assets named '{}'", derived.suffix),
            ));
        }
        derived_records.push(DerivedRecord {
            guid: derived_guid(cooked.guid, &derived.suffix),
            kind: derived.kind,
            output: OutputRecord {
                file: format!(
                    "{}.{}",
                    derived_name(&job.name, &derived.suffix),
                    derived.extension
                ),
                hash: ContentHash::of(&derived.bytes),
            },
            suffix: derived.suffix,
        });
        derived_bytes.push(derived.bytes);
    }

    let record = AssetRecord {
        processor: processor.id().to_owned(),
        processor_version: processor.version(),
        format_version: processor.format_version(),
        guid: cooked.guid,
        kind: processor.kind(),
        key: key.finish(),
        output: OutputRecord {
            file: format!("{}.{}", job.name, processor.cooked_extension()),
            hash: ContentHash::of(&cooked.bytes),
        },
        deps,
        derived: derived_records,
    };
    Ok(JobResult {
        record,
        bytes: cooked.bytes,
        derived: derived_bytes,
    })
}

/// The only way a processor may read inputs. Every read is recorded as a dependency.
pub struct CookContext<'i> {
    input: &'i dyn InputSource,
    platform: String,
    config: String,
    /// Keys of the declared, already-cooked dependencies (empty while declaring).
    declared: BTreeMap<String, ContentHash>,
    deps: Vec<Dependency>,
    /// GUID → logical name of the referenced assets.
    refs: BTreeMap<Guid, String>,
}

impl std::fmt::Debug for CookContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CookContext")
            .field("platform", &self.platform)
            .field("config", &self.config)
            .field("declared", &self.declared)
            .field("deps", &self.deps)
            .finish_non_exhaustive()
    }
}

impl CookContext<'_> {
    pub fn platform(&self) -> &str {
        &self.platform
    }

    pub fn config(&self) -> &str {
        &self.config
    }

    /// Location of a project file, for error messages only (never read it directly).
    pub fn display_path(&self, project_relative: &str) -> PathBuf {
        self.input.describe(project_relative)
    }

    /// Reads a project file (path relative to the project, `/` separators) and records it.
    pub fn read_file(&mut self, project_relative: &str) -> Result<Vec<u8>, CookError> {
        let rel = Path::new(project_relative);
        let inside = rel.components().all(|c| matches!(c, Component::Normal(_)));
        if !inside || project_relative.contains('\\') {
            return Err(CookError::invalid(
                rel,
                "processors may only read project-relative paths with '/' separators",
            ));
        }
        let bytes = self
            .input
            .read(project_relative)
            .map_err(|e| CookError::io(&self.input.describe(project_relative), e))?;
        self.deps.push(Dependency::File {
            path: project_relative.to_owned(),
            hash: ContentHash::of(&bytes),
        });
        Ok(bytes)
    }

    /// Reads the intermediate source of asset `name` handled by `processor`.
    pub fn read_source(
        &mut self,
        processor: &dyn Processor,
        name: &str,
    ) -> Result<Vec<u8>, CookError> {
        self.read_file(&crate::source_path(name, processor.source_extension()))
    }

    /// The logical name of the asset with `guid` (an `AssetRef` in this asset's source). Declare
    /// it in [`Processor::asset_dependencies`] to use its cooked key.
    pub fn resolve(&self, guid: Guid) -> Result<&str, CookError> {
        self.refs
            .get(&guid)
            .map(String::as_str)
            .ok_or(CookError::UnresolvedReference(guid))
    }

    /// Reads a bulk sidecar of asset `name` (handled by `processor`), tracked like any file,
    /// and checks it against its recorded hash (catches tampering and Git LFS pointers).
    pub fn read_bulk(
        &mut self,
        processor: &dyn Processor,
        name: &str,
        bulk: &crate::bulk::BulkRef,
    ) -> Result<Vec<u8>, CookError> {
        let source = crate::source_path(name, processor.source_extension());
        let dir = source.rsplit_once('/').map_or("", |(d, _)| d);
        let path = if dir.is_empty() {
            bulk.file.clone()
        } else {
            format!("{dir}/{}", bulk.file)
        };
        let bytes = self.read_file(&path)?;
        crate::bulk::verify(bulk, &bytes).map_err(|problem| {
            CookError::invalid(
                &self.input.describe(&path),
                format!("bulk sidecar {problem}"),
            )
        })?;
        Ok(bytes)
    }

    /// Records that cooking used external tool `name` at `version` (its identity string).
    pub fn depend_on_tool(&mut self, name: &str, version: &str) {
        self.deps.push(Dependency::Tool {
            name: name.to_owned(),
            version: version.to_owned(),
        });
    }

    /// Uses declared dependency `name` while cooking and records it: any change to it (or to
    /// anything it depends on) recooks this asset. Only dependencies returned by
    /// [`Processor::asset_dependencies`] are available.
    pub fn depend_on_asset(&mut self, name: &str) -> Result<ContentHash, CookError> {
        let key = *self
            .declared
            .get(name)
            .ok_or_else(|| CookError::UndeclaredDependency(name.to_owned()))?;
        self.deps.push(Dependency::Asset {
            name: name.to_owned(),
            key,
        });
        Ok(key)
    }
}
