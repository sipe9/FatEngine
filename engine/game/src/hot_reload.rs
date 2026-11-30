//! Hot reload of cooked assets into the running game (M3.9): the content's [`AssetWatch`]
//! finds changed assets, and the map's [`Placement`] swaps them into the renderer scene.
//! Editor builds see edited intermediate files; loose packaged builds see a new cook.

use std::time::{Duration, Instant};

use fe_io::AssetLoader;
use fe_render::scene::Scene;

use crate::content::{AssetWatch, Content};
use crate::placement::{Placement, Reloaded};

/// How often the content is checked for changes.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug)]
pub(crate) struct AssetReload {
    watch: AssetWatch,
    placement: Placement,
    next_poll: Instant,
    /// Passes that changed something.
    reloads: u64,
    last: Option<Reloaded>,
}

impl AssetReload {
    /// Watches `content` for the assets `placement` uses; `None` if the content cannot change.
    pub(crate) fn new(content: &Content, placement: Placement) -> Option<AssetReload> {
        let watch = content.asset_watch()?;
        tracing::info!("asset hot reload watching content");
        Some(AssetReload {
            watch,
            placement,
            next_poll: Instant::now() + POLL_INTERVAL,
            reloads: 0,
            last: None,
        })
    }

    /// Applies changed assets (at most every [`POLL_INTERVAL`]).
    pub(crate) fn poll(&mut self, loader: &AssetLoader, scene: &mut Scene) {
        let now = Instant::now();
        if now < self.next_poll {
            return;
        }
        self.next_poll = now + POLL_INTERVAL;
        let changed = {
            fe_core::profile_scope!("asset watch");
            self.watch.changed()
        };
        if changed.is_empty() {
            return;
        }
        fe_core::profile_scope!("asset hot reload");
        let reloaded = self.placement.reload(loader, scene, &changed);
        if !reloaded.is_empty() {
            self.reloads += 1;
            self.last = Some(reloaded);
        }
    }

    /// For automation (`engine_info.assets`).
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    pub(crate) fn report(this: Option<&AssetReload>) -> serde_json::Value {
        let Some(this) = this else {
            return serde_json::json!({ "hot_reload": false, "reloads": 0 });
        };
        serde_json::json!({
            "hot_reload": true,
            "reloads": this.reloads,
            "last": this.last.as_ref().map(|r| serde_json::json!({
                "meshes": r.meshes,
                "materials": r.materials,
                "textures": r.textures,
                "scenes": r.scenes,
                "failed": r.failed.iter().map(|(guid, error)| serde_json::json!({
                    "guid": guid.to_string(),
                    "error": error,
                })).collect::<Vec<_>>(),
            })),
        })
    }
}
