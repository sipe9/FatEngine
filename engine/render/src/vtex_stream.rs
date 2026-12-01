//! Virtual texture streaming, the CPU side (virtual-texturing.md, M5.4).
//!
//! Every tile of every virtual texture has a global id (its texture's `tile_base` + its index,
//! level 0 first). Tiles stream into fixed atlases of slots, one atlas per pixel format:
//! 1. [`TileStreamer::requests`] takes a frame's feedback: each requested tile and its
//!    ancestors (up to the mip tail) are marked used by that frame; the absent ones are queued,
//!    **coarsest first**, so the nearest stand-in improves as soon as anything lands.
//! 2. [`TileStreamer::update`] reads queued tiles through each texture's [`PageSource`] (a
//!    bounded number in flight) and installs completed ones into free slots of their atlas, or
//!    in place of the least recently used tile the latest requests did not touch. If every
//!    slot holds a touched tile, the read is dropped (counted) and requested again later.
//! 3. The GPU side ([`crate::vtex`]) uploads the installed tiles and the page table entries
//!    ([`page_entries`]: each tile's slot or its nearest resident ancestor's, else the tail).
//!
//! The mip tail is always resident (a regular texture), so a lookup never finds nothing:
//! missing tiles show coarser data until they arrive.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use fe_asset::stream::PageSource;
use fe_asset::texture::{tail_level, tile_count, tile_index, tiles_across};

use crate::types::{VT_ENTRY_SLOT_BITS, VT_ENTRY_TAIL};

/// Most tile reads in flight at once.
pub const MAX_IN_FLIGHT: usize = 64;
/// Frames a requested tile is protected from eviction: feedback reports each pixel once in 16
/// frames (a rotating pattern), so a tile still in view may go unreported for up to 15 frames.
pub const PROTECT_FRAMES: u32 = 16;

/// The page table entries of a texture (`size` texels across, tail at `tail`) whose tile `i`
/// sits in `slots[i]`: each tile's own slot, else its nearest resident ancestor's, else
/// [`VT_ENTRY_TAIL`].
pub fn page_entries(size: u32, tail: u32, slots: &[Option<u32>]) -> Vec<u32> {
    let mut out = Vec::with_capacity(slots.len());
    for level in 0..tail {
        let n = tiles_across(size, level);
        for y in 0..n {
            for x in 0..n {
                let entry = (level..tail)
                    .find_map(|e| {
                        let shift = e - level;
                        slots[tile_index(size, e, x >> shift, y >> shift)]
                            .map(|slot| slot | (e << VT_ENTRY_SLOT_BITS))
                    })
                    .unwrap_or(VT_ENTRY_TAIL);
                out.push(entry);
            }
        }
    }
    out
}

/// What [`TileStreamer::update`] installed: copy each layer's bytes into slot `slot` of that
/// layer's atlas.
#[derive(Debug)]
pub struct Install {
    pub slot: u32,
    /// (atlas, bytes) per layer of the stack.
    pub layers: Vec<(usize, Vec<u8>)>,
}

/// Streaming counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VtStats {
    /// Tiles in all (a stack's tile counts once), resident ones, and slots.
    pub tiles: u32,
    pub resident: u32,
    pub slots: u32,
    pub queued: u32,
    /// Layer reads in flight.
    pub in_flight: u32,
    /// Layer reads done but not installed yet.
    pub completed: u32,
    /// Tiles the latest requests asked for that were not resident.
    pub missing: u32,
    pub loads: u64,
    pub evictions: u64,
    /// Tile reads that failed (damaged data, I/O errors).
    pub failures: u64,
    /// Tiles dropped because every slot held a tile the latest requests touched.
    pub dropped: u64,
}

impl VtStats {
    /// Nothing is queued, in flight or waiting, and the latest requests found every tile they
    /// asked for resident.
    pub fn settled(&self) -> bool {
        self.queued == 0 && self.in_flight == 0 && self.completed == 0 && self.missing == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Absent,
    Queued,
    /// Reads in flight for its layers.
    Loading,
    /// In this slot (of every layer's atlas).
    Resident(u32),
}

#[derive(Debug, Clone, Copy)]
struct Tile {
    state: State,
    /// The latest request frame that touched it (it or a finer tile under it).
    last_used: u32,
}

/// A layer of a stack: its atlas and where its tiles come from.
#[derive(Debug)]
struct Layer {
    atlas: usize,
    source: Option<Arc<dyn PageSource>>,
}

/// Virtual textures of one size streamed together (M5.5): one tile id space, one page table,
/// one slot index per tile in every layer's atlas. A texture alone is a stack of one.
#[derive(Debug)]
struct Stack {
    size: u32,
    tail: u32,
    first: u32,
    layers: Vec<Layer>,
    tiles: Vec<Tile>,
    /// The page table entries changed since [`TileStreamer::take_dirty`].
    dirty: bool,
}

impl Stack {
    /// A stack streams only if every layer has a source (otherwise its layers would disagree
    /// on what a slot holds); it draws its tails.
    fn streams(&self) -> bool {
        self.layers.iter().all(|l| l.source.is_some())
    }
}

/// One layer of a tile: its bytes or why the read failed.
type LayerRead = Result<Vec<u8>, String>;

/// Layer reads done: (stack, tile, layer, read).
type Completed = Arc<Mutex<VecDeque<(u32, u32, usize, LayerRead)>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Which tiles are resident and what to load next.
#[derive(Debug, Default)]
pub struct TileStreamer {
    stacks: Vec<Stack>,
    /// Slot → (stack, tile). One slot space for every atlas: a slot holds the same stack tile
    /// in each of its layers' atlases.
    owners: Vec<Option<(u32, u32)>>,
    free: Vec<u32>,
    /// (stack, tile) to read, in order.
    queue: VecDeque<(u32, u32)>,
    in_flight: usize,
    completed: Completed,
    /// Layers read so far of tiles whose other layers are still in flight.
    partial: std::collections::HashMap<(u32, u32), Vec<Option<LayerRead>>>,
    request_frame: u32,
    tiles: u32,
    stats: VtStats,
    /// Failures logged so far (only the first few are).
    logged: u32,
}

impl TileStreamer {
    /// Sets the slot count (once, with the first atlas: every atlas has as many slots).
    pub fn set_slots(&mut self, slots: u32) {
        if self.owners.is_empty() {
            self.owners = vec![None; slots as usize];
            self.free = (0..slots).rev().collect();
        }
    }

    /// Adds a stack `size` texels across (its layers follow with [`TileStreamer::add_layer`]);
    /// returns its index and first tile id.
    pub fn add_stack(&mut self, size: u32) -> (usize, u32) {
        let first = self.tiles;
        let count = tile_count(size);
        self.stacks.push(Stack {
            size,
            tail: tail_level(size),
            first,
            layers: Vec::new(),
            tiles: vec![
                Tile {
                    state: State::Absent,
                    last_used: 0,
                };
                count
            ],
            dirty: true,
        });
        self.tiles += count as u32;
        (self.stacks.len() - 1, first)
    }

    /// Adds a layer to `stack`, its tiles going to atlas `atlas` and coming from `source`
    /// (`None`: the stack never streams and draws its tails). Layers are added before any
    /// request reaches the stack.
    pub fn add_layer(&mut self, stack: usize, atlas: usize, source: Option<Arc<dyn PageSource>>) {
        self.stacks[stack].layers.push(Layer { atlas, source });
    }

    /// A stack of one layer; its first tile id.
    pub fn add_texture(
        &mut self,
        size: u32,
        atlas: usize,
        source: Option<Arc<dyn PageSource>>,
    ) -> u32 {
        let (stack, first) = self.add_stack(size);
        self.add_layer(stack, atlas, source);
        first
    }

    /// The first tile id of stack `stack`.
    pub fn stack_first(&self, stack: usize) -> u32 {
        self.stacks[stack].first
    }

    /// Tiles of every stack.
    pub fn tile_total(&self) -> u32 {
        self.tiles
    }

    /// The stack and tile a global tile id names.
    fn locate(&self, id: u32) -> Option<(u32, u32)> {
        let index = self
            .stacks
            .partition_point(|t| t.first <= id)
            .checked_sub(1)?;
        let t = &self.stacks[index];
        let local = id - t.first;
        (local < t.tiles.len() as u32).then_some((index as u32, local))
    }

    /// Level and coordinates of tile `local` of stack `t`.
    fn level_of(t: &Stack, local: u32) -> (u32, u32, u32) {
        let mut rest = local;
        for level in 0..t.tail {
            let n = tiles_across(t.size, level);
            if rest < n * n {
                return (level, rest % n, rest / n);
            }
            rest -= n * n;
        }
        unreachable!("tile {local} is beyond the tiled levels")
    }

    /// A request list from the frame numbered `frame` (global tile ids, each once).
    pub fn requests(&mut self, frame: u32, ids: &[u32]) {
        self.request_frame = frame;
        let mut missing = 0;
        for &id in ids {
            let Some((ti, local)) = self.locate(id) else {
                continue;
            };
            let t = &mut self.stacks[ti as usize];
            if !matches!(t.tiles[local as usize].state, State::Resident(_)) {
                missing += 1;
            }
            let streams = t.streams();
            let (level, x, y) = Self::level_of(t, local);
            // The chain up to the tail, coarsest first.
            for e in (level..t.tail).rev() {
                let shift = e - level;
                let tile = tile_index(t.size, e, x >> shift, y >> shift);
                let entry = &mut t.tiles[tile];
                entry.last_used = frame;
                if entry.state == State::Absent && streams {
                    entry.state = State::Queued;
                    self.queue.push_back((ti, tile as u32));
                }
            }
        }
        self.stats.missing = missing;
    }

    /// Starts queued reads and installs up to `max_installs` completed tiles (evicting as
    /// needed); what to copy into the atlases.
    pub fn update(&mut self, max_installs: usize) -> Vec<Install> {
        while self.in_flight < MAX_IN_FLIGHT {
            let Some((ti, tile)) = self.queue.pop_front() else {
                break;
            };
            let t = &mut self.stacks[ti as usize];
            if t.tiles[tile as usize].state != State::Queued {
                continue;
            }
            let sources: Option<Vec<Arc<dyn PageSource>>> =
                t.layers.iter().map(|l| l.source.clone()).collect();
            let Some(sources) = sources else {
                t.tiles[tile as usize].state = State::Absent;
                continue;
            };
            t.tiles[tile as usize].state = State::Loading;
            for (layer, source) in sources.into_iter().enumerate() {
                self.in_flight += 1;
                let completed = Arc::clone(&self.completed);
                source.read(
                    tile,
                    Box::new(move |result| {
                        lock(&completed).push_back((ti, tile, layer, result));
                    }),
                );
            }
        }
        let mut installs = Vec::new();
        while installs.len() < max_installs {
            let Some((ti, tile, layer, result)) = lock(&self.completed).pop_front() else {
                break;
            };
            self.in_flight -= 1;
            let layer_count = self.stacks[ti as usize].layers.len();
            let parts = self
                .partial
                .entry((ti, tile))
                .or_insert_with(|| (0..layer_count).map(|_| None).collect());
            parts[layer] = Some(result);
            if parts.iter().any(Option::is_none) {
                continue;
            }
            let parts = self.partial.remove(&(ti, tile)).expect("just completed");
            if self.stacks[ti as usize].tiles[tile as usize].state != State::Loading {
                continue;
            }
            let mut layers = Vec::with_capacity(layer_count);
            let mut failure = None;
            for (l, part) in parts.into_iter().enumerate() {
                match part.expect("every layer") {
                    Ok(bytes) => layers.push((self.stacks[ti as usize].layers[l].atlas, bytes)),
                    Err(reason) => failure = Some(reason),
                }
            }
            if let Some(reason) = failure {
                self.stats.failures += 1;
                if self.logged < 8 {
                    self.logged += 1;
                    tracing::warn!(
                        stack = ti,
                        tile,
                        "virtual texture tile read failed: {reason}"
                    );
                }
                self.stacks[ti as usize].tiles[tile as usize].state = State::Absent;
                continue;
            }
            let Some(slot) = self.free.pop().or_else(|| self.evict()) else {
                self.stats.dropped += 1;
                self.stacks[ti as usize].tiles[tile as usize].state = State::Absent;
                continue;
            };
            let t = &mut self.stacks[ti as usize];
            t.tiles[tile as usize].state = State::Resident(slot);
            t.dirty = true;
            self.owners[slot as usize] = Some((ti, tile));
            self.stats.loads += 1;
            installs.push(Install { slot, layers });
        }
        installs
    }

    /// Frees the slot holding the least recently used tile that no request of the last
    /// [`PROTECT_FRAMES`] frames touched (feedback samples a pixel once in that many frames, so
    /// a more recent tile may still be in view).
    fn evict(&mut self) -> Option<u32> {
        let stacks = &self.stacks;
        let recent = self.request_frame.saturating_sub(PROTECT_FRAMES - 1);
        let (slot, (ti, tile)) = self
            .owners
            .iter()
            .enumerate()
            .filter_map(|(s, o)| o.map(|o| (s as u32, o)))
            .filter(|(_, (ti, tile))| stacks[*ti as usize].tiles[*tile as usize].last_used < recent)
            .min_by_key(|(_, (ti, tile))| stacks[*ti as usize].tiles[*tile as usize].last_used)?;
        let t = &mut self.stacks[ti as usize];
        t.tiles[tile as usize].state = State::Absent;
        t.dirty = true;
        self.owners[slot as usize] = None;
        self.stats.evictions += 1;
        Some(slot)
    }

    /// Stacks whose page table entries changed since the last call, with their entries.
    pub fn take_dirty(&mut self) -> Vec<(usize, Vec<u32>)> {
        let mut out = Vec::new();
        for (i, t) in self.stacks.iter_mut().enumerate() {
            if t.dirty {
                t.dirty = false;
                let slots: Vec<Option<u32>> = t
                    .tiles
                    .iter()
                    .map(|tile| match tile.state {
                        State::Resident(s) => Some(s),
                        _ => None,
                    })
                    .collect();
                out.push((i, page_entries(t.size, t.tail, &slots)));
            }
        }
        out
    }

    pub fn stats(&self) -> VtStats {
        let mut resident = 0;
        let mut queued = 0;
        for t in &self.stacks {
            for tile in &t.tiles {
                match tile.state {
                    State::Resident(_) => resident += 1,
                    State::Queued => queued += 1,
                    State::Absent | State::Loading => {}
                }
            }
        }
        VtStats {
            tiles: self.tiles,
            resident,
            slots: self.owners.len() as u32,
            queued,
            in_flight: self.in_flight as u32,
            completed: lock(&self.completed).len() as u32,
            ..self.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tiles whose bytes are their own index (synchronous).
    #[derive(Debug)]
    struct Indexed;

    impl PageSource for Indexed {
        fn read(&self, page: u32, done: fe_asset::stream::PageDone) {
            done(Ok(vec![page as u8; 4]));
        }
    }

    /// Every entry points at a resident tile of its chain (or the tail if none is).
    fn check_entries(s: &TileStreamer) {
        for t in &s.stacks {
            let slots: Vec<Option<u32>> = t
                .tiles
                .iter()
                .map(|tile| match tile.state {
                    State::Resident(s) => Some(s),
                    _ => None,
                })
                .collect();
            let entries = page_entries(t.size, t.tail, &slots);
            for (i, &e) in entries.iter().enumerate() {
                if e == VT_ENTRY_TAIL {
                    continue;
                }
                let slot = e & ((1 << VT_ENTRY_SLOT_BITS) - 1);
                let owner = s.owners[slot as usize].expect("an owned slot");
                let (level, x, y) = TileStreamer::level_of(t, i as u32);
                let (ol, ox, oy) = TileStreamer::level_of(t, owner.1);
                assert!(ol >= level && ox == x >> (ol - level) && oy == y >> (ol - level));
                assert_eq!(e >> VT_ENTRY_SLOT_BITS, ol);
            }
        }
    }

    fn streamer(slots: u32) -> TileStreamer {
        let mut s = TileStreamer::default();
        s.set_slots(slots);
        let atlas = 0;
        // 512²: level 0 is 4 x 4 tiles (0..16), level 1 2 x 2 (16..20).
        assert_eq!(s.add_texture(512, atlas, Some(Arc::new(Indexed))), 0);
        s
    }

    #[test]
    fn a_requested_tile_brings_its_ancestors_coarse_first() {
        let mut s = streamer(8);
        s.requests(1, &[5]);
        // Tile 5 is level 0 (1, 1): its parent is level 1 (0, 0) = 16.
        assert_eq!(
            s.queue.iter().copied().collect::<Vec<_>>(),
            [(0, 16), (0, 5)]
        );
        assert_eq!(s.stats().missing, 1);
        let installs = s.update(16);
        assert_eq!(installs.len(), 2);
        assert_eq!(
            installs[0].layers[0].1, [16; 4],
            "the coarser tile lands first"
        );
        let dirty = s.take_dirty();
        assert_eq!(dirty.len(), 1);
        check_entries(&s);
        // Requested again, everything is resident.
        s.requests(2, &[5]);
        assert!(s.stats().settled());
        assert!(s.take_dirty().is_empty());
    }

    #[test]
    fn the_least_recently_used_untouched_tile_is_evicted() {
        let mut s = streamer(2);
        s.requests(1, &[0]);
        s.update(16);
        // Tiles 16 (parent) and 0 fill the atlas. Tile 15 (level 0 (3, 3), parent 19) needs
        // both slots. Within the feedback period the old tiles may still be in view: the reads
        // are dropped, nothing is evicted.
        s.requests(10, &[15]);
        assert!(s.update(16).is_empty());
        assert_eq!(s.stats().evictions, 0);
        assert!(s.stats().dropped >= 1);
        // Past it (no request touched them for PROTECT_FRAMES frames) they give way.
        s.requests(1 + PROTECT_FRAMES, &[15]);
        let installs = s.update(16);
        assert_eq!(installs.len(), 2);
        assert_eq!(s.stats().evictions, 2);
        check_entries(&s);
        // Everything touched at once does not fit: reads are dropped, nothing touched evicted.
        s.requests(2 + PROTECT_FRAMES, &[0, 15]);
        s.update(16);
        let stats = s.stats();
        assert!(stats.dropped >= 1 && stats.resident == 2, "{stats:?}");
        check_entries(&s);
    }

    #[test]
    fn entries_stay_valid_through_random_request_sequences() {
        let mut s = TileStreamer::default();
        s.set_slots(9);
        s.add_texture(512, 0, Some(Arc::new(Indexed)));
        s.add_texture(1024, 0, Some(Arc::new(Indexed)));
        // A stack of two layers in different atlases.
        let (stack, _) = s.add_stack(256);
        s.add_layer(stack, 0, Some(Arc::new(Indexed)));
        s.add_layer(stack, 1, Some(Arc::new(Indexed)));
        let total = s.tile_total();
        let mut rng = fe_math::SplitMix64(7);
        for frame in 1..200 {
            let ids: Vec<u32> = (0..rng.next_u64() % 4)
                .map(|_| (rng.next_u64() % u64::from(total)) as u32)
                .collect();
            s.requests(frame, &ids);
            s.update(1 + (rng.next_u64() % 4) as usize);
            s.take_dirty();
            check_entries(&s);
            let stats = s.stats();
            assert!(stats.resident <= stats.slots);
        }
        assert!(s.stats().evictions > 0);
    }

    #[test]
    fn failed_reads_leave_tiles_absent() {
        #[derive(Debug)]
        struct Failing;
        impl PageSource for Failing {
            fn read(&self, _: u32, done: fe_asset::stream::PageDone) {
                done(Err("damaged".into()));
            }
        }
        let mut s = TileStreamer::default();
        s.set_slots(4);
        s.add_texture(256, 0, Some(Arc::new(Failing)));
        s.requests(1, &[2]);
        assert!(s.update(16).is_empty());
        let stats = s.stats();
        assert_eq!((stats.failures, stats.resident), (1, 0));
        // Without a source nothing is queued.
        let mut s = TileStreamer::default();
        s.set_slots(4);
        s.add_texture(256, 0, None);
        s.requests(1, &[2]);
        assert_eq!(s.stats().queued, 0);
    }
}
