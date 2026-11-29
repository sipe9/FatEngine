//! Cook planning, parallel execution, up-to-date checks and dependency tracking (D-022, D-023).
//!
//! A cook runs in two phases:
//! 1. **Plan** (sequential, cheap): every asset declares the assets it depends on (through the
//!    tracking context, or reused from the cook DB when none of its files changed). This builds
//!    a DAG; cycles are reported with their full path.
//! 2. **Execute** (parallel): worker threads take assets whose dependencies are finished,
//!    decide reuse vs. cook, and run the processor. A unit of work is fully described by
//!    (asset name, processor, dependency keys), so a multi-process executor can slot in later.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{Condvar, Mutex};

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;

use crate::CookError;
use crate::db::{AssetRecord, CookDb, Dependency, OutputRecord};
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
    /// Cooks the asset with logical name `name` (e.g. `Maps/Boot`). Declared dependencies are
    /// already cooked; their keys are available through [`CookContext::depend_on_asset`].
    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError>;
}

/// The output of a processor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookedAsset {
    pub guid: Guid,
    pub bytes: Vec<u8>,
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
}

impl<'p> Session<'p> {
    pub(crate) fn new(
        project_dir: &Path,
        platform: &str,
        config: &str,
        processors: &'p [&'p dyn Processor],
        old: Option<CookDb>,
        sink: Sink,
    ) -> Result<Session<'p>, CookError> {
        let content_dir = project_dir.join("Content");
        let mut sources = BTreeMap::new();
        for (index, processor) in processors.iter().enumerate() {
            for path in crate::find_sources(&content_dir, processor.source_extension())? {
                let name = crate::logical_name(&content_dir, &path)?;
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
        Ok(Session {
            input: LocalInput {
                project_dir: project_dir.to_path_buf(),
            },
            platform: platform.to_owned(),
            config: config.to_owned(),
            processors,
            sources,
            old,
            sink,
        })
    }

    pub(crate) fn source_names(&self) -> Vec<String> {
        self.sources.keys().cloned().collect()
    }

    fn context(&self) -> CookContext<'_> {
        CookContext {
            input: &self.input,
            platform: self.platform.clone(),
            config: self.config.clone(),
            declared: BTreeMap::new(),
            deps: Vec::new(),
        }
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
                        Dependency::Asset { .. } => true,
                    })
            });
            let (deps, files_unchanged) = match reusable_scan {
                Some(record) => (
                    record
                        .deps
                        .iter()
                        .filter_map(|d| match d {
                            Dependency::Asset { name, .. } => Some(name.clone()),
                            Dependency::File { .. } => None,
                        })
                        .collect(),
                    true,
                ),
                None => {
                    let mut ctx = self.context();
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

    /// Plans and executes `roots` (and their dependencies) on up to `jobs` worker threads.
    pub(crate) fn run(&self, roots: &[String], jobs: usize) -> Result<Results, CookError> {
        let nodes = self.plan(roots)?;
        let mut dependents = vec![Vec::new(); nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            for &dep in &node.deps {
                dependents[dep].push(i);
            }
        }
        let state = Mutex::new(ExecState {
            waiting_on: nodes.iter().map(|n| n.deps.len()).collect(),
            ready: (0..nodes.len())
                .filter(|&i| nodes[i].deps.is_empty())
                .collect(),
            keys: vec![None; nodes.len()],
            results: BTreeMap::new(),
            in_flight: 0,
            errors: Vec::new(),
        });
        let wake = Condvar::new();
        let workers = jobs.clamp(1, nodes.len().max(1));

        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| self.worker(&nodes, &dependents, &state, &wake));
            }
        });

        let mut state = state
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.errors.is_empty() {
            // Deterministic error reporting regardless of thread timing.
            state.errors.sort_by(|a, b| a.0.cmp(&b.0));
            return Err(state.errors.swap_remove(0).1);
        }
        Ok(state.results)
    }

    fn worker(
        &self,
        nodes: &[Node],
        dependents: &[Vec<usize>],
        state: &Mutex<ExecState>,
        wake: &Condvar,
    ) {
        loop {
            let (index, dep_keys) = {
                let mut guard = lock(state);
                loop {
                    if !guard.errors.is_empty() {
                        return;
                    }
                    if let Some(index) = guard.ready.pop_front() {
                        guard.in_flight += 1;
                        let dep_keys: BTreeMap<String, ContentHash> = nodes[index]
                            .deps
                            .iter()
                            .map(|&d| {
                                (
                                    nodes[d].name.clone(),
                                    guard.keys[d].expect("dependency done"),
                                )
                            })
                            .collect();
                        break (index, dep_keys);
                    }
                    if guard.in_flight == 0 {
                        return; // nothing ready and nothing running: all done
                    }
                    guard = wake
                        .wait(guard)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            };

            let node = &nodes[index];
            let result = self.process(node, dep_keys);

            let mut guard = lock(state);
            guard.in_flight -= 1;
            match result {
                Ok((record, outcome)) => {
                    guard.keys[index] = Some(record.key);
                    guard.results.insert(node.name.clone(), (record, outcome));
                    for &dependent in &dependents[index] {
                        guard.waiting_on[dependent] -= 1;
                        if guard.waiting_on[dependent] == 0 {
                            guard.ready.push_back(dependent);
                        }
                    }
                }
                Err(e) => guard.errors.push((node.name.clone(), e)),
            }
            wake.notify_all();
        }
    }

    /// Phase 2 for one asset: reuse the previous result or cook.
    fn process(
        &self,
        node: &Node,
        dep_keys: BTreeMap<String, ContentHash>,
    ) -> Result<(AssetRecord, Outcome), CookError> {
        let processor = self.processors[node.processor];
        if node.files_unchanged
            && let Some(old) = self.old_record(&node.name)
        {
            let deps_unchanged = old.deps.iter().all(|d| match d {
                Dependency::Asset { name, key } => dep_keys.get(name) == Some(key),
                Dependency::File { .. } => true, // verified during planning
            });
            if deps_unchanged && self.sink.hash_of(&old.output.file) == Some(old.output.hash) {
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
        };
        let result = execute_job(&job, self.processors, &self.input)?;
        self.sink.write(&result.record.output.file, result.bytes)?;
        Ok((result.record, Outcome::Cooked))
    }
}

#[derive(Debug)]
struct ExecState {
    waiting_on: Vec<usize>,
    ready: VecDeque<usize>,
    keys: Vec<Option<ContentHash>>,
    results: Results,
    in_flight: usize,
    errors: Vec<(String, CookError)>,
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

/// Reads from a project directory on the local file system.
#[derive(Debug, Clone)]
pub struct LocalInput {
    pub project_dir: PathBuf,
}

impl InputSource for LocalInput {
    fn read(&self, project_relative: &str) -> std::io::Result<Vec<u8>> {
        std::fs::read(self.project_dir.join(project_relative))
    }

    fn describe(&self, project_relative: &str) -> PathBuf {
        self.project_dir.join(project_relative)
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
}

/// The result of a [`CookJob`]: the record (dependencies, key, output hash) and the output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobResult {
    pub record: AssetRecord,
    pub bytes: Vec<u8>,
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
        };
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
    };
    Ok(JobResult {
        record,
        bytes: cooked.bytes,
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
        self.read_file(&format!("Content/{name}.{}", processor.source_extension()))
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
