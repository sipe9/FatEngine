//! Shader libraries of a run (M2.3): loaded at startup in both run modes (cooked files in
//! packaged builds, cook-on-the-fly in editor builds), reported to automation, and hot
//! reloaded in editor builds when shader sources change.
//!
//! Pipelines are not built from them yet (M2.4); every reload bumps the library's
//! `generation`, which is what pipeline rebuilds will key on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use fe_asset::shader::ShaderLibrary;

use crate::content::{Content, ContentError};

/// How often editor builds look for changed shader sources.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// File types hot reload watches.
const WATCHED_EXTENSIONS: [&str; 3] = ["hlsl", "hlsli", "fshader"];

#[derive(Debug)]
struct Loaded {
    library: ShaderLibrary,
    generation: u32,
}

/// What hot reload changed (pipelines built from these libraries must follow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShaderChange {
    Reloaded(String),
    Removed(String),
}

/// Source file fingerprint: (path, modified time, length) of every watched file.
type Fingerprint = Vec<(PathBuf, Option<SystemTime>, u64)>;

fn fingerprint(dirs: &[PathBuf]) -> Fingerprint {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|e| WATCHED_EXTENSIONS.iter().any(|w| e == *w))
            {
                let meta = entry.metadata().ok();
                files.push((
                    path,
                    meta.as_ref().and_then(|m| m.modified().ok()),
                    meta.map_or(0, |m| m.len()),
                ));
            }
        }
    }
    files.sort();
    files
}

#[derive(Debug)]
struct HotReload {
    dirs: Vec<PathBuf>,
    fingerprint: Fingerprint,
    next_poll: Instant,
}

/// The run's shader libraries.
#[derive(Debug)]
pub(crate) struct Shaders {
    libraries: BTreeMap<String, Loaded>,
    hot_reload: Option<HotReload>,
    reloads: u64,
}

fn log_loaded(name: &str, library: &ShaderLibrary) {
    // Smoke tests compare these lines across run modes (cooked bytecode parity).
    tracing::info!(
        name = %name,
        entries = library.entries.len(),
        digest = %library.short_digest(),
        "shader library loaded"
    );
}

impl Shaders {
    pub(crate) fn load(content: &Content) -> Result<Shaders, ContentError> {
        let mut libraries = BTreeMap::new();
        for name in content.shader_libraries()? {
            let library = content.load_shader_library(&name)?;
            log_loaded(&name, &library);
            libraries.insert(
                name,
                Loaded {
                    library,
                    generation: 0,
                },
            );
        }
        let dirs = content.shader_source_dirs();
        let hot_reload = (!dirs.is_empty()).then(|| HotReload {
            fingerprint: fingerprint(&dirs),
            dirs,
            next_poll: Instant::now() + POLL_INTERVAL,
        });
        if hot_reload.is_some() {
            tracing::info!("shader hot reload watching sources");
        }
        Ok(Shaders {
            libraries,
            hot_reload,
            reloads: 0,
        })
    }

    pub(crate) fn get(&self, name: &str) -> Option<&ShaderLibrary> {
        self.libraries.get(name).map(|l| &l.library)
    }

    /// Libraries for automation (`engine_info.shaders`).
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    pub(crate) fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "hot_reload": self.hot_reload.is_some(),
            "reloads": self.reloads,
            "libraries": self.libraries.iter().map(|(name, l)| serde_json::json!({
                "name": name,
                "entries": l.library.entries.len(),
                "features": l.library.features,
                "digest": l.library.short_digest(),
                "generation": l.generation,
            })).collect::<Vec<_>>(),
        })
    }

    /// Editor builds: if shader sources changed, recook every library (only changed entry
    /// points recompile, the rest come from the DDC) and swap in those whose bytecode changed.
    /// A failing shader keeps its previous version and logs the compiler's diagnostics.
    pub(crate) fn poll_hot_reload(&mut self, content: &Content) -> Vec<ShaderChange> {
        let mut changes = Vec::new();
        let Some(watch) = &mut self.hot_reload else {
            return changes;
        };
        let now = Instant::now();
        if now < watch.next_poll {
            return changes;
        }
        watch.next_poll = now + POLL_INTERVAL;
        let current = fingerprint(&watch.dirs);
        if current == watch.fingerprint {
            return changes;
        }
        watch.fingerprint = current;
        fe_core::profile_scope!("shader hot reload");
        let started = Instant::now();
        let names = match content.shader_libraries() {
            Ok(names) => names,
            Err(e) => {
                tracing::error!("shader hot reload: cannot list shader libraries: {e}");
                return changes;
            }
        };
        // Libraries whose asset is gone (listing succeeded, so this is a real deletion).
        let removed: Vec<String> = self
            .libraries
            .keys()
            .filter(|known| !names.contains(known))
            .cloned()
            .collect();
        for name in removed {
            self.libraries.remove(&name);
            self.reloads += 1;
            tracing::info!(name = %name, "shader library removed");
            changes.push(ShaderChange::Removed(name));
        }
        for name in names {
            match content.load_shader_library(&name) {
                // The complete library decides (features and names matter, not only bytecode).
                Ok(library) => match self.libraries.get_mut(&name) {
                    Some(loaded) if loaded.library == library => {}
                    Some(loaded) => {
                        loaded.library = library;
                        loaded.generation += 1;
                        self.reloads += 1;
                        changes.push(ShaderChange::Reloaded(name.clone()));
                        fe_core::stat_add!("shader.reloads", 1);
                        tracing::info!(
                            name = %name,
                            generation = loaded.generation,
                            digest = %loaded.library.short_digest(),
                            "shader library reloaded"
                        );
                    }
                    None => {
                        log_loaded(&name, &library);
                        self.libraries.insert(
                            name,
                            Loaded {
                                library,
                                generation: 0,
                            },
                        );
                    }
                },
                Err(e) => {
                    tracing::error!("shader hot reload failed, keeping the previous version: {e}");
                }
            }
        }
        tracing::debug!(
            ms = started.elapsed().as_millis() as u64,
            "shader hot reload pass"
        );
        changes
    }
}

/// Whether `path` is a file hot reload reacts to (tests).
#[cfg_attr(not(test), allow(dead_code, reason = "tests"))]
fn watched(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| WATCHED_EXTENSIONS.iter().any(|w| e == *w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_change_with_watched_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = vec![dir.path().to_path_buf()];
        std::fs::create_dir_all(dir.path().join("Shaders")).unwrap();
        std::fs::write(dir.path().join("Shaders/a.hlsl"), "x").unwrap();
        let first = fingerprint(&dirs);
        assert_eq!(first.len(), 1);
        std::fs::write(dir.path().join("notes.txt"), "ignored").unwrap();
        assert_eq!(fingerprint(&dirs), first);
        std::fs::write(dir.path().join("Shaders/a.hlsl"), "xy").unwrap();
        assert_ne!(fingerprint(&dirs), first, "size change must be seen");
        assert!(watched(Path::new("x.fshader")));
        assert!(!watched(Path::new("x.fmap")));
    }
}
