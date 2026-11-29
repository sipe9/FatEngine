//! Pipelines built from cooked shader libraries, rebuilt when a library changes (hot reload).

use std::collections::HashMap;
use std::sync::Arc;

use fe_asset::shader::{ShaderLibrary, ShaderStage};
use fe_rhi_d3d12::{ComputePipeline, Device};

/// Why a pipeline could not be provided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineError {
    MissingEntry {
        library: String,
        entry: String,
        permutation: u32,
    },
    WrongStage {
        library: String,
        entry: String,
        stage: ShaderStage,
    },
    Create(String),
}

impl std::fmt::Display for PipelineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PipelineError::MissingEntry {
                library,
                entry,
                permutation,
            } => write!(
                f,
                "{library} has no entry '{entry}' in permutation {permutation}"
            ),
            PipelineError::WrongStage {
                library,
                entry,
                stage,
            } => write!(
                f,
                "{library} entry '{entry}' is a {stage:?} shader, not compute"
            ),
            PipelineError::Create(e) => write!(f, "pipeline creation failed: {e}"),
        }
    }
}

impl std::error::Error for PipelineError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    library: String,
    entry: String,
    permutation: u32,
}

#[derive(Debug)]
struct Cached {
    digest: [u8; 32],
    pipeline: Arc<ComputePipeline>,
}

/// Compute pipelines by (library, entry, permutation). A library with a new digest (hot
/// reload) rebuilds its pipelines on [`PipelineCache::refresh`] or next use; old pipelines are
/// released once the GPU is done with them (RHI deferred destruction).
#[derive(Debug)]
pub struct PipelineCache {
    device: Arc<Device>,
    compute: HashMap<Key, Cached>,
}

impl PipelineCache {
    pub fn new(device: Arc<Device>) -> PipelineCache {
        PipelineCache {
            device,
            compute: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.compute.len()
    }

    pub fn is_empty(&self) -> bool {
        self.compute.is_empty()
    }

    fn build(
        &self,
        name: &str,
        library: &ShaderLibrary,
        entry: &str,
        permutation: u32,
    ) -> Result<ComputePipeline, PipelineError> {
        let shader =
            library
                .entry(entry, permutation)
                .ok_or_else(|| PipelineError::MissingEntry {
                    library: name.to_owned(),
                    entry: entry.to_owned(),
                    permutation,
                })?;
        if shader.stage != ShaderStage::Compute {
            return Err(PipelineError::WrongStage {
                library: name.to_owned(),
                entry: entry.to_owned(),
                stage: shader.stage,
            });
        }
        self.device
            .create_compute_pipeline(&format!("{name}:{entry}#{permutation}"), &shader.bytecode)
            .map_err(|e| PipelineError::Create(e.to_string()))
    }

    /// The compute pipeline for `entry` / `permutation` of library `name`, built (or rebuilt,
    /// if the library changed) as needed.
    pub fn compute(
        &mut self,
        name: &str,
        library: &ShaderLibrary,
        entry: &str,
        permutation: u32,
    ) -> Result<Arc<ComputePipeline>, PipelineError> {
        let key = Key {
            library: name.to_owned(),
            entry: entry.to_owned(),
            permutation,
        };
        if let Some(cached) = self.compute.get(&key)
            && cached.digest == library.digest
        {
            return Ok(Arc::clone(&cached.pipeline));
        }
        let pipeline = Arc::new(self.build(name, library, entry, permutation)?);
        self.compute.insert(
            key,
            Cached {
                digest: library.digest,
                pipeline: Arc::clone(&pipeline),
            },
        );
        Ok(pipeline)
    }

    /// Rebuilds every cached pipeline of library `name` from its new version. Returns how
    /// many were rebuilt; pipelines whose entry disappeared are dropped.
    pub fn refresh(&mut self, name: &str, library: &ShaderLibrary) -> Result<usize, PipelineError> {
        let keys: Vec<Key> = self
            .compute
            .iter()
            .filter(|(k, c)| k.library == name && c.digest != library.digest)
            .map(|(k, _)| k.clone())
            .collect();
        let mut rebuilt = 0;
        for key in keys {
            match self.build(name, library, &key.entry, key.permutation) {
                Ok(pipeline) => {
                    self.compute.insert(
                        key,
                        Cached {
                            digest: library.digest,
                            pipeline: Arc::new(pipeline),
                        },
                    );
                    rebuilt += 1;
                }
                Err(PipelineError::MissingEntry { .. }) => {
                    self.compute.remove(&key);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(rebuilt)
    }

    /// Drops every pipeline of a library that no longer exists.
    pub fn forget(&mut self, name: &str) {
        self.compute.retain(|k, _| k.library != name);
    }
}
