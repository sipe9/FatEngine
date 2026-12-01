//! Virtual geometry page streaming, the CPU side (virtual-geometry.md, M4.6).
//!
//! Every page of every virtual mesh has a global index. Root pages are always resident (in the
//! page buffer's root area); the others stream into a fixed pool of [`PAGE_SIZE`] slots:
//! 1. GPU selection *touches* the page of every cluster it would draw with every page resident,
//!    and of every cluster it does draw: at most once per page and frame, into a request list
//!    that is read back a few frames later.
//! 2. [`Streamer::requests`] marks the touched pages (and their dependencies) used, and queues
//!    the absent ones with their dependencies, coarser pages first.
//! 3. [`Streamer::update`] reads queued pages through each mesh's [`PageSource`] (a bounded
//!    number in flight) and installs completed ones into free slots, evicting the least
//!    recently used pages that the latest requests did not touch. Then it recomputes residency.
//! 4. The renderer uploads the installed pages, the page table (global page → byte offset in
//!    the page buffer) and the group residency.
//!
//! **Group residency** decides where the GPU may refine. A group is *resident* when every
//! member's page is resident and, recursively, so is every group its outputs are members of.
//! The GPU draws a group's members instead of its outputs only if its error is too coarse *and*
//! it is resident, so:
//! - every drawn cluster's page is resident (a drawn cluster is a member of a resident group,
//!   or a root), the nearest resident ancestors standing in for what is still streaming;
//! - the cut stays crack free: if a finer group is refined, so is every coarser group its
//!   outputs belong to (errors grow up the DAG, and residency does by construction).
//!
//! A page's *dependencies* are the pages its groups need to become resident; requesting a page
//! queues them all, so a requested page becomes useful as soon as it lands.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use fe_asset::vgeo::{NONE, PAGE_SIZE, PageSource, VirtualGeometry};

/// A page table entry of a page that is not resident.
pub const NOT_RESIDENT: u32 = u32::MAX;
/// Most page reads in flight at once.
pub const MAX_IN_FLIGHT: usize = 32;

/// What [`Streamer::update`] installed: copy `bytes` into pool slot `slot`.
#[derive(Debug)]
pub struct Install {
    pub slot: u32,
    pub bytes: Vec<u8>,
}

/// Streaming counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamStats {
    /// Streamed pages in all, and resident ones.
    pub pages: u32,
    pub resident: u32,
    /// Pool slots.
    pub slots: u32,
    pub queued: u32,
    pub in_flight: u32,
    /// Read but not installed yet.
    pub completed: u32,
    /// Pages the latest requests touched that were not resident.
    pub missing: u32,
    /// Pages the latest read-back frame touched that were not resident *when it rendered*:
    /// nonzero if that frame drew coarser stand-ins (the measure of streaming catch-up).
    pub stand_ins: u32,
    pub loads: u64,
    pub evictions: u64,
    /// Reads that failed (damaged data, I/O errors).
    pub failures: u64,
    /// Reads dropped because every slot held a page the latest requests touched.
    pub dropped: u64,
}

impl StreamStats {
    /// Nothing is queued, in flight or waiting, and the latest requests found every page they
    /// touched resident.
    pub fn settled(&self) -> bool {
        self.queued == 0 && self.in_flight == 0 && self.completed == 0 && self.missing == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Always resident, at this byte offset of the page buffer.
    Root(u32),
    Absent,
    Queued,
    Loading,
    /// In this pool slot.
    Resident(u32),
}

#[derive(Debug)]
struct PageInfo {
    mesh: u32,
    local: u32,
    state: State,
    /// The latest request frame that touched it.
    last_used: u32,
    /// Frames `since..until` drew with it resident (streamed pages; see [`Streamer::begin_frame`]).
    since: u32,
    until: u32,
}

impl PageInfo {
    /// Whether frame `frame` rendered with this page resident.
    fn resident_at(&self, frame: u32) -> bool {
        match self.state {
            State::Root(_) => true,
            _ => self.since <= frame && frame < self.until,
        }
    }
}

#[derive(Debug)]
struct StreamMesh {
    first_page: u32,
    first_group: u32,
    source: Option<Arc<dyn PageSource>>,
    /// Per group: its members' streamed pages (local indices) and the groups its outputs are
    /// members of.
    member_pages: Vec<Vec<u32>>,
    outputs: Vec<Vec<u32>>,
    /// Groups, coarsest first.
    order: Vec<u32>,
    /// Per page: the pages to load with it (local, sorted, roots excluded); empty for roots.
    deps: Vec<Vec<u32>>,
}

type Completed = Arc<Mutex<VecDeque<(u32, Result<Vec<u8>, String>)>>>;

/// Which pages are resident and what to load next.
#[derive(Debug, Default)]
pub struct Streamer {
    meshes: Vec<StreamMesh>,
    pages: Vec<PageInfo>,
    /// Pool slot → global page.
    slots: Vec<Option<u32>>,
    free: Vec<u32>,
    queue: VecDeque<u32>,
    in_flight: usize,
    completed: Completed,
    request_frame: u32,
    /// The frame being prepared: pages installed now are drawn from it on.
    frame: u32,
    group_resident: Vec<u32>,
    stats: StreamStats,
    /// Failures logged so far (only the first few are).
    logged: u32,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Streamer {
    /// Adds a virtual mesh whose root pages lie at `root_offsets` in the page buffer; returns
    /// its first global page and group. Without a `source`, its streamed pages never load.
    pub fn add_mesh(
        &mut self,
        vgeo: &VirtualGeometry,
        source: Option<Arc<dyn PageSource>>,
        root_offsets: &[u32],
    ) -> (u32, u32) {
        let first_page = self.pages.len() as u32;
        let first_group = self.group_resident.len() as u32;
        let mesh = self.meshes.len() as u32;
        let roots = vgeo.root_pages;
        let page_count = vgeo.page_count() as u32;
        for local in 0..page_count {
            self.pages.push(PageInfo {
                mesh,
                local,
                state: root_offsets
                    .get(local as usize)
                    .filter(|_| local < roots)
                    .map_or(State::Absent, |o| State::Root(*o)),
                last_used: 0,
                since: u32::MAX,
                until: 0,
            });
        }
        let groups = vgeo.groups.len();
        let mut member_pages = Vec::with_capacity(groups);
        let mut outputs = Vec::with_capacity(groups);
        for g in &vgeo.groups {
            let mut pages: Vec<u32> = g
                .members
                .iter()
                .map(|m| vgeo.clusters[*m as usize].page)
                .filter(|p| *p >= roots)
                .collect();
            pages.sort_unstable();
            pages.dedup();
            member_pages.push(pages);
            let mut out: Vec<u32> = g
                .children
                .iter()
                .map(|c| vgeo.clusters[*c as usize].group)
                .filter(|g| *g != NONE)
                .collect();
            out.sort_unstable();
            out.dedup();
            outputs.push(out);
        }
        let mut order: Vec<u32> = (0..groups as u32).collect();
        order.sort_by_key(|g| std::cmp::Reverse(vgeo.groups[*g as usize].level));
        // Each group's page closure, coarsest first (its outputs' groups are coarser).
        let mut closure: Vec<Vec<u32>> = vec![Vec::new(); groups];
        for &g in &order {
            let mut pages = member_pages[g as usize].clone();
            for o in &outputs[g as usize] {
                pages.extend_from_slice(&closure[*o as usize]);
            }
            pages.sort_unstable();
            pages.dedup();
            closure[g as usize] = pages;
        }
        let mut deps: Vec<Vec<u32>> = vec![Vec::new(); page_count as usize];
        for c in &vgeo.clusters {
            if c.group != NONE && c.page >= roots {
                deps[c.page as usize].extend_from_slice(&closure[c.group as usize]);
            }
        }
        for d in &mut deps {
            d.sort_unstable();
            d.dedup();
        }
        self.meshes.push(StreamMesh {
            first_page,
            first_group,
            source,
            member_pages,
            outputs,
            order,
            deps,
        });
        self.group_resident.extend(std::iter::repeat_n(0, groups));
        self.stats.pages += page_count - roots.min(page_count);
        self.recompute();
        (first_page, first_group)
    }

    /// Global pages, root pages included.
    pub fn page_count(&self) -> u32 {
        self.pages.len() as u32
    }

    /// Streamed (non-root) pages of every mesh.
    pub fn streamed_pages(&self) -> u32 {
        self.stats.pages
    }

    /// Resizes the pool to `slots`; every streamed page is evicted (the pool's contents are
    /// gone, e.g. a new page buffer). Reads in flight still install when they complete.
    pub fn reset_pool(&mut self, slots: u32) {
        let frame = self.frame;
        for page in &mut self.pages {
            if let State::Resident(_) = page.state {
                page.state = State::Absent;
                page.until = frame;
            }
        }
        self.slots = vec![None; slots as usize];
        self.free = (0..slots).rev().collect();
        self.recompute();
    }

    /// Pool slots.
    pub fn slots(&self) -> u32 {
        self.slots.len() as u32
    }

    /// Numbers the frame being prepared (increasing): pages [`Streamer::update`] installs are
    /// drawn from this frame on, and request lists name the frame that wrote them, so
    /// [`StreamStats::stand_ins`] knows what each frame drew with.
    pub fn begin_frame(&mut self, frame: u32) {
        self.frame = frame;
    }

    /// A request list read back from the GPU, written by the frame numbered `frame`.
    pub fn requests(&mut self, frame: u32, pages: &[u32]) {
        self.request_frame = frame;
        let mut missing = 0;
        let mut stand_ins = 0;
        for &p in pages {
            let Some(info) = self.pages.get(p as usize) else {
                continue;
            };
            if let State::Root(_) = info.state {
                continue;
            }
            let (mesh, local) = (info.mesh as usize, info.local);
            if !matches!(info.state, State::Resident(_)) {
                missing += 1;
            }
            if !info.resident_at(frame) {
                stand_ins += 1;
            }
            let first = self.meshes[mesh].first_page;
            let deps = &self.meshes[mesh].deps[local as usize];
            for d in deps.iter().chain(std::iter::once(&local)) {
                let page = &mut self.pages[(first + d) as usize];
                page.last_used = frame;
                if page.state == State::Absent {
                    page.state = State::Queued;
                    self.queue.push_back(first + d);
                }
            }
        }
        self.stats.missing = missing;
        self.stats.stand_ins = stand_ins;
    }

    /// Starts queued reads, installs up to `max_installs` completed pages (evicting as needed)
    /// and recomputes residency; what to copy into the pool.
    pub fn update(&mut self, max_installs: usize) -> Vec<Install> {
        while self.in_flight < MAX_IN_FLIGHT {
            let Some(p) = self.queue.pop_front() else {
                break;
            };
            let info = &mut self.pages[p as usize];
            if info.state != State::Queued {
                continue;
            }
            info.state = State::Loading;
            self.in_flight += 1;
            let mesh = &self.meshes[info.mesh as usize];
            let completed = Arc::clone(&self.completed);
            let done = Box::new(move |result| lock(&completed).push_back((p, result)));
            match &mesh.source {
                Some(source) => source.read(info.local, done),
                None => done(Err("the mesh has no page source".into())),
            }
        }
        let mut installs = Vec::new();
        let mut changed = false;
        while installs.len() < max_installs {
            let Some((p, result)) = lock(&self.completed).pop_front() else {
                break;
            };
            self.in_flight -= 1;
            if self.pages[p as usize].state != State::Loading {
                continue;
            }
            let bytes = match result {
                Ok(bytes) if bytes.len() <= PAGE_SIZE => bytes,
                Ok(_) | Err(_) => {
                    self.stats.failures += 1;
                    if self.logged < 8 {
                        self.logged += 1;
                        let reason = result.err().unwrap_or_else(|| "page too large".into());
                        tracing::warn!(page = p, "virtual geometry page read failed: {reason}");
                    }
                    self.pages[p as usize].state = State::Absent;
                    continue;
                }
            };
            let Some(slot) = self.free.pop().or_else(|| self.evict()) else {
                self.stats.dropped += 1;
                self.pages[p as usize].state = State::Absent;
                continue;
            };
            let info = &mut self.pages[p as usize];
            info.state = State::Resident(slot);
            info.since = self.frame;
            info.until = u32::MAX;
            self.slots[slot as usize] = Some(p);
            self.stats.loads += 1;
            installs.push(Install { slot, bytes });
            changed = true;
        }
        if changed {
            self.recompute();
        }
        installs
    }

    /// Frees the slot of the least recently used page the latest requests did not touch.
    fn evict(&mut self) -> Option<u32> {
        let (slot, page) = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(s, p)| p.map(|p| (s as u32, p)))
            .filter(|(_, p)| self.pages[*p as usize].last_used < self.request_frame)
            .min_by_key(|(_, p)| self.pages[*p as usize].last_used)?;
        let info = &mut self.pages[page as usize];
        info.state = State::Absent;
        info.until = self.frame;
        self.slots[slot as usize] = None;
        self.stats.evictions += 1;
        Some(slot)
    }

    fn resident(&self, page: u32) -> bool {
        matches!(
            self.pages[page as usize].state,
            State::Root(_) | State::Resident(_)
        )
    }

    /// Group residency from page residency (see the module docs).
    fn recompute(&mut self) {
        for mesh in &self.meshes {
            for &g in &mesh.order {
                let pages_in = mesh.member_pages[g as usize]
                    .iter()
                    .all(|p| self.resident(mesh.first_page + p));
                let outputs_in = mesh.outputs[g as usize]
                    .iter()
                    .all(|o| self.group_resident[(mesh.first_group + o) as usize] != 0);
                self.group_resident[(mesh.first_group + g) as usize] =
                    u32::from(pages_in && outputs_in);
            }
        }
    }

    /// Per global group: 1 if resident (the GPU may refine it).
    pub fn group_resident(&self) -> &[u32] {
        &self.group_resident
    }

    /// Per global page: its byte offset in the page buffer, whose pool starts at `pool_base`, or
    /// [`NOT_RESIDENT`].
    pub fn page_table(&self, pool_base: u32) -> Vec<u32> {
        self.pages
            .iter()
            .map(|p| match p.state {
                State::Root(offset) => offset,
                State::Resident(slot) => pool_base + slot * PAGE_SIZE as u32,
                _ => NOT_RESIDENT,
            })
            .collect()
    }

    pub fn stats(&self) -> StreamStats {
        let resident = self
            .pages
            .iter()
            .filter(|p| matches!(p.state, State::Resident(_)))
            .count() as u32;
        StreamStats {
            resident,
            slots: self.slots.len() as u32,
            queued: self
                .pages
                .iter()
                .filter(|p| p.state == State::Queued)
                .count() as u32,
            in_flight: self.in_flight as u32,
            completed: lock(&self.completed).len() as u32,
            ..self.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use fe_asset::vgeo::{BvhNode, InlinePages, LodSphere, Page, VCluster, VGroup};

    use super::*;

    fn cluster(page: u32, level: u32, group: u32) -> VCluster {
        let lod = LodSphere {
            center: [0.0; 3],
            radius: 1.0,
            error: 0.0,
        };
        VCluster {
            page,
            offset: 0,
            vertex_count: 3,
            triangle_count: 1,
            material: 0,
            level,
            group,
            bounds: [0.0; 4],
            lod,
            parent_lod: lod,
            q_min: [0; 3],
            q_bits: [0; 3],
            attributes: 0,
            uv_min: [0.0; 2],
            uv_scale: [0.0; 2],
        }
    }

    /// Two roots on page 0, each with its own branch:
    /// - root R1 ← group 1 (members A on page 1, B on page 2) ← group 0 (members C, D on
    ///   page 3; A and B are its outputs);
    /// - root R2 ← group 2 (member E on page 4).
    fn dag() -> Arc<VirtualGeometry> {
        let clusters = vec![
            cluster(0, 2, NONE), // 0: R1
            cluster(1, 1, 1),    // 1: A
            cluster(2, 1, 1),    // 2: B
            cluster(3, 0, 0),    // 3: C
            cluster(3, 0, 0),    // 4: D
            cluster(0, 1, NONE), // 5: R2
            cluster(4, 0, 2),    // 6: E
        ];
        let group = |level, members: Vec<u32>, children: Vec<u32>| VGroup {
            level,
            lod: clusters[0].lod,
            members,
            children,
        };
        let groups = vec![
            group(0, vec![3, 4], vec![1, 2]),
            group(1, vec![1, 2], vec![0]),
            group(0, vec![6], vec![5]),
        ];
        Arc::new(VirtualGeometry {
            origin: [0.0; 3],
            step: 1.0,
            clusters,
            groups,
            bvh: vec![BvhNode {
                bounds: [0.0; 4],
                lod: LodSphere {
                    center: [0.0; 3],
                    radius: 1.0,
                    error: f32::INFINITY,
                },
                children: [NONE; 4],
                first_cluster: 0,
                cluster_count: 0,
            }],
            bvh_clusters: Vec::new(),
            pages: (0..5u8).map(|k| Page { bytes: vec![k; 16] }).collect(),
            root_pages: 1,
            streamed: Vec::new(),
            page_section: 0,
            section: None,
            levels: 3,
            source_triangles: 0,
        })
    }

    fn streamer(slots: u32) -> Streamer {
        let vgeo = dag();
        let mut s = Streamer::default();
        let source: Arc<dyn PageSource> = Arc::new(InlinePages(Arc::clone(&vgeo)));
        assert_eq!(s.add_mesh(&vgeo, Some(source), &[0]), (0, 0));
        s.reset_pool(slots);
        s
    }

    #[test]
    fn a_requested_page_brings_its_dependencies_coarse_first() {
        let mut s = streamer(8);
        assert_eq!(s.group_resident(), [0, 0, 0]);
        s.requests(1, &[3]);
        assert_eq!(s.queue.iter().copied().collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(s.stats().missing, 1);
        let installs = s.update(16);
        assert_eq!(installs.len(), 3);
        assert_eq!(installs[0].bytes, [1; 16], "the coarser page lands first");
        // Groups 1 and 0 are resident; group 2's page was never requested.
        assert_eq!(s.group_resident(), [1, 1, 0]);
        let table = s.page_table(1000);
        assert_eq!(table[0], 0, "root page");
        assert!(table[1..4].iter().all(|o| *o >= 1000));
        assert_eq!(table[4], NOT_RESIDENT);
        s.requests(2, &[3]);
        assert!(s.stats().settled());
    }

    #[test]
    fn residency_is_monotonic_up_the_dag() {
        // Page 3 alone does not make group 0 resident: its outputs' group needs pages 1 and 2.
        let mut s = streamer(8);
        s.pages[3].state = State::Resident(0);
        s.recompute();
        assert_eq!(s.group_resident(), [0, 0, 0]);
        s.pages[1].state = State::Resident(1);
        s.pages[2].state = State::Resident(2);
        s.recompute();
        assert_eq!(s.group_resident(), [1, 1, 0]);
        // Losing a coarser page un-refines the finer group too.
        s.pages[1].state = State::Absent;
        s.recompute();
        assert_eq!(s.group_resident(), [0, 0, 0]);
    }

    #[test]
    fn the_least_recently_used_untouched_page_is_evicted() {
        let mut s = streamer(2);
        s.requests(1, &[1]);
        assert_eq!(s.update(16).len(), 2, "pages 1 and 2");
        assert_eq!(s.group_resident(), [0, 1, 0]);
        // Page 4 needs a slot: pages 1 and 2 were not touched by frame 5's requests.
        s.requests(5, &[4]);
        let installs = s.update(16);
        assert_eq!(installs.len(), 1);
        assert_eq!(installs[0].bytes, [4; 16]);
        assert_eq!(s.stats().evictions, 1);
        assert_eq!(s.group_resident(), [0, 0, 1], "group 1 lost a page");
        // Everything touched at once does not fit: the read is dropped, nothing touched is
        // evicted.
        s.requests(6, &[1, 4]);
        s.update(16);
        let stats = s.stats();
        assert!(stats.dropped >= 1 && stats.resident == 2, "{stats:?}");
    }

    #[test]
    fn stand_ins_judge_each_frame_by_what_it_rendered_with() {
        let mut s = streamer(1);
        // Frames 1 and 2 render without page 4; its request (from frame 1) is read back
        // during frame 3, and the page drawn from frame 3 on.
        s.begin_frame(3);
        s.requests(1, &[4]);
        assert_eq!(s.stats().stand_ins, 1);
        assert_eq!(s.update(16).len(), 1);
        s.begin_frame(4);
        // Frame 2 drew a stand-in, although the page is resident by its readback.
        s.requests(2, &[4]);
        let stats = s.stats();
        assert_eq!((stats.missing, stats.stand_ins), (0, 1));
        s.begin_frame(5);
        s.requests(3, &[4]);
        assert_eq!(s.stats().stand_ins, 0, "frame 3 had the page");
        // Page 1 evicts page 4 during frame 6: frame 5 still drew page 4, frame 6 not.
        s.begin_frame(6);
        s.requests(4, &[1]);
        s.update(16);
        assert_eq!(s.stats().evictions, 1);
        s.begin_frame(7);
        s.requests(5, &[4]);
        assert_eq!(
            s.stats().stand_ins,
            0,
            "frame 5 rendered before the eviction"
        );
        s.requests(6, &[4]);
        assert_eq!(s.stats().stand_ins, 1);
    }

    #[test]
    fn failed_reads_leave_pages_absent() {
        let vgeo = dag();
        let mut s = Streamer::default();
        s.add_mesh(&vgeo, None, &[0]);
        s.reset_pool(4);
        s.requests(1, &[4]);
        assert!(s.update(16).is_empty());
        let stats = s.stats();
        assert_eq!((stats.failures, stats.resident), (1, 0));
        // A new pool starts empty.
        let mut s = streamer(4);
        s.requests(1, &[4]);
        s.update(16);
        s.reset_pool(4);
        assert_eq!(s.stats().resident, 0);
        assert_eq!(s.group_resident(), [0, 0, 0]);
    }
}
