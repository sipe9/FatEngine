//! The world radiance cache (GI v2 step 1, docs/research/gi-v2-design.md;
//! `RadianceCache.hlsli`): a sparse spatial hash table of irradiance with no range limit, in
//! place of the probe clipmap ([`crate::gi`]) when it is on.
//!
//! - An entry is a world cell at a level of detail facing one of six axis directions. Levels
//!   follow the distance from the camera: the finest (cells of [`CacheSettings::cell`]) reaches
//!   [`CacheSettings::near`], each level after twice as far with cells twice as large, and
//!   lookups blend the two levels around a point's distance.
//! - Lookups from the camera's view (the gather) and the warm rays (sent from the camera in every
//!   direction) allocate entries and mark them used; entries unused for
//!   [`CacheSettings::stale_frames`] are swept.
//! - Each frame the young entries and as many of the old ones as the rest of
//!   [`CacheSettings::update_budget`] allows (each at evenly spaced frames, all of them when they
//!   fit) trace their own rays: the cost follows the budget, not the scene.
//!
//! Each frame, in order: the update list is emptied, stale entries swept and entries listed, the
//! listed entries updated, the warm rays traced; then shading looks the cache up.

/// Slots of the table at most and at least (powers of two; the sweep dispatches a thread a slot
/// in one dimension).
pub const MAX_SLOTS_LOG2: u32 = 21;
pub const MIN_SLOTS_LOG2: u32 = 12;

/// The world radiance cache's settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheSettings {
    /// The table's slots, log 2 ([`MIN_SLOTS_LOG2`] to [`MAX_SLOTS_LOG2`]); each holds a 4-byte
    /// key and a 48-byte entry.
    pub slots_log2: u32,
    /// The finest level's cell size (metres).
    pub cell: f32,
    /// The distance the finest level reaches (metres).
    pub near: f32,
    /// Entries updated each frame at most.
    pub update_budget: u32,
    /// Rays from the camera each frame that allocate the entries where they hit.
    pub warm_rays: u32,
    /// The longest running mean an entry keeps, in updates (then a moving mean of that
    /// length).
    pub max_updates: u32,
    /// Frames an entry lives without a lookup using it.
    pub stale_frames: u32,
}

impl Default for CacheSettings {
    fn default() -> Self {
        CacheSettings {
            slots_log2: 20,
            cell: 0.25,
            near: 4.0,
            update_budget: 32 * 1024,
            warm_rays: 16 * 1024,
            max_updates: 256,
            stale_frames: 120,
        }
    }
}

impl CacheSettings {
    /// The settings made valid: slots within their limits, a positive cell size and near
    /// distance (the near distance at least a cell), an update budget of 64 to a quarter of the
    /// slots, 64 to 262144 warm rays, 2 to 1024 updates, 2 frames or more to live.
    pub fn validated(self) -> CacheSettings {
        let slots_log2 = self.slots_log2.clamp(MIN_SLOTS_LOG2, MAX_SLOTS_LOG2);
        let cell = if self.cell > 0.0 && self.cell.is_finite() {
            self.cell
        } else {
            0.25
        };
        let near = if self.near.is_finite() {
            self.near.max(cell)
        } else {
            4.0
        };
        CacheSettings {
            slots_log2,
            cell,
            near,
            update_budget: self.update_budget.clamp(64, (1 << slots_log2) / 4),
            warm_rays: self.warm_rays.clamp(64, 1 << 18),
            max_updates: self.max_updates.clamp(2, 1024),
            stale_frames: self.stale_frames.max(2),
        }
    }

    /// Slots in the table.
    pub fn slots(&self) -> u32 {
        1 << self.slots_log2
    }

    /// The level of detail (fractional) at distance `d` from the camera, as
    /// `RadianceCache.hlsli`'s `cache_level`.
    pub fn level(&self, d: f32) -> f32 {
        (d.max(self.near) / self.near).log2()
    }

    /// A level's cell size (metres).
    pub fn cell_size(&self, level: u32) -> f32 {
        self.cell * (1u64 << level) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validated_keeps_the_defaults() {
        assert_eq!(
            CacheSettings::default().validated(),
            CacheSettings::default()
        );
    }

    #[test]
    fn validated_clamps() {
        let s = CacheSettings {
            slots_log2: 40,
            cell: -1.0,
            near: 0.01,
            update_budget: u32::MAX,
            warm_rays: 1,
            max_updates: 0,
            stale_frames: 0,
        }
        .validated();
        assert_eq!(s.slots_log2, MAX_SLOTS_LOG2);
        assert_eq!(s.cell, 0.25);
        assert_eq!(s.near, 0.25);
        assert_eq!(s.update_budget, s.slots() / 4);
        assert_eq!(s.warm_rays, 64);
        assert_eq!(s.max_updates, 2);
        assert_eq!(s.stale_frames, 2);
    }

    #[test]
    fn levels_double_with_distance() {
        let s = CacheSettings::default();
        assert_eq!(s.level(1.0), 0.0);
        assert_eq!(s.level(4.0), 0.0);
        assert_eq!(s.level(8.0), 1.0);
        assert_eq!(s.level(512.0), 7.0);
        // At 500 m a cell is 32 m: a level's cells are an eighth of its distance or less.
        assert_eq!(s.cell_size(7), 32.0);
    }
}
