//! The render graph (renderer.md: render graph; M2.6).
//!
//! Each frame, passes declare which resources they use and how ([`TextureUse`], [`BufferUse`]).
//! [`RenderGraph::compile`] turns that into:
//! - **culling**: passes that contribute nothing to an output (an imported resource or a pass
//!   with side effects) are dropped, and their callbacks never run;
//! - **validation**: a transient resource must be written before it is read;
//! - **barriers**: every resource's state is tracked through the passes, and exactly the
//!   needed transitions are emitted (plus UAV→UAV barriers between dependent shader writes);
//!   imported resources end in their declared final state;
//! - **transient memory**: each transient lives from its first to its last use; transients
//!   with disjoint lifetimes share (alias) memory slots, packed greedily per heap category.
//!
//! Compilation is backend-neutral (placement sizes come from a [`PlacementOracle`]), so all of
//! it is unit- and property-tested without a GPU. Execution on D3D12 is in [`execute`].

#[cfg(windows)]
pub mod execute;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fmt;

use fe_rhi::{
    BufferAccess, BufferView, Format, HeapCategory, Requirements, TextureLayout, TextureUsage,
};

#[cfg(windows)]
pub use execute::{
    CaptureReport, DeviceOracle, Executed, External, PassContext, PendingCapture, Resources,
    TransientPool,
};

/// Placeholder pass context where no GPU backend exists.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct PassContext<'c>(std::marker::PhantomData<&'c ()>);

/// A resource of one graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceId(pub(crate) u32);

impl ResourceId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// What a graph resource is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceDesc {
    Texture {
        width: u32,
        height: u32,
        format: Format,
        usage: TextureUsage,
    },
    Buffer {
        size: u64,
    },
}

impl ResourceDesc {
    fn is_texture(&self) -> bool {
        matches!(self, ResourceDesc::Texture { .. })
    }
}

/// How a pass uses a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureUse {
    RenderTarget,
    /// Read in shaders (SRV).
    Sampled,
    /// Read/written in shaders (UAV).
    Storage,
    CopySource,
    CopyDest,
    /// Depth test and write (depth buffers).
    DepthWrite,
}

/// How a pass uses a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferUse {
    ShaderRead(BufferView),
    Storage(BufferView),
    CopySource,
    CopyDest,
    Indirect,
    /// Bound as the index buffer of draws.
    Index,
    /// Written by acceleration structure builds and refits (M7.1: the scene's TLAS).
    AccelerationStructureBuild,
    /// Read by ray queries (bound through an acceleration structure view the owner keeps).
    AccelerationStructure,
}

/// A texture or buffer use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Use {
    Texture(TextureUse),
    Buffer(BufferUse),
}

/// The state a resource is in (texture layout or buffer access).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Texture(TextureLayout),
    Buffer(BufferAccess),
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            State::Texture(l) => write!(f, "texture:{l:?}"),
            State::Buffer(a) => write!(f, "buffer:{a:?}"),
        }
    }
}

impl Use {
    /// Whether the use writes (a transient must be written before it is read).
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Use::Texture(
                TextureUse::RenderTarget
                    | TextureUse::Storage
                    | TextureUse::CopyDest
                    | TextureUse::DepthWrite
            ) | Use::Buffer(
                BufferUse::Storage(_) | BufferUse::CopyDest | BufferUse::AccelerationStructureBuild
            )
        )
    }

    pub fn state(&self) -> State {
        match self {
            Use::Texture(t) => State::Texture(match t {
                TextureUse::RenderTarget => TextureLayout::RenderTarget,
                TextureUse::Sampled => TextureLayout::ShaderResource,
                TextureUse::Storage => TextureLayout::UnorderedAccess,
                TextureUse::CopySource => TextureLayout::CopySource,
                TextureUse::CopyDest => TextureLayout::CopyDest,
                TextureUse::DepthWrite => TextureLayout::DepthWrite,
            }),
            Use::Buffer(b) => State::Buffer(match b {
                BufferUse::ShaderRead(_) => BufferAccess::ShaderRead,
                BufferUse::Storage(_) => BufferAccess::UnorderedAccess,
                BufferUse::CopySource => BufferAccess::CopySource,
                BufferUse::CopyDest => BufferAccess::CopyDest,
                BufferUse::Indirect => BufferAccess::IndirectArgument,
                BufferUse::Index => BufferAccess::IndexBuffer,
                BufferUse::AccelerationStructureBuild => BufferAccess::AccelerationStructureWrite,
                BufferUse::AccelerationStructure => BufferAccess::AccelerationStructureRead,
            }),
        }
    }

    fn is_unordered(&self) -> bool {
        matches!(
            self,
            Use::Texture(TextureUse::Storage) | Use::Buffer(BufferUse::Storage(_))
        )
    }

    fn label(&self) -> String {
        match self {
            Use::Texture(t) => format!("{t:?}"),
            Use::Buffer(BufferUse::ShaderRead(v)) => format!("ShaderRead({v:?})"),
            Use::Buffer(BufferUse::Storage(v)) => format!("Storage({v:?})"),
            Use::Buffer(b) => format!("{b:?}"),
        }
    }
}

/// Graph construction or compilation errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphError {
    /// A transient resource is read before any pass wrote it.
    ReadBeforeWrite { pass: String, resource: String },
    /// A pass uses one resource in two different ways.
    ConflictingUse { pass: String, resource: String },
    /// A texture use on a buffer or the reverse.
    WrongKind { pass: String, resource: String },
    /// A texture use its [`TextureUsage`] does not allow (e.g. `Storage` without `storage`).
    UsageNotAllowed { pass: String, resource: String },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::ReadBeforeWrite { pass, resource } => {
                write!(
                    f,
                    "pass '{pass}' reads '{resource}' before any pass writes it"
                )
            }
            GraphError::ConflictingUse { pass, resource } => {
                write!(f, "pass '{pass}' uses '{resource}' in two different ways")
            }
            GraphError::WrongKind { pass, resource } => {
                write!(
                    f,
                    "pass '{pass}' uses '{resource}' as the wrong kind of resource"
                )
            }
            GraphError::UsageNotAllowed { pass, resource } => {
                write!(
                    f,
                    "pass '{pass}' uses '{resource}' in a way its texture usage does not allow"
                )
            }
        }
    }
}

impl std::error::Error for GraphError {}

/// Placement requirements of transient resources (backend-specific).
pub trait PlacementOracle {
    fn requirements(&self, desc: &ResourceDesc) -> Requirements;
}

#[derive(Debug)]
pub(crate) struct ResourceNode {
    pub(crate) name: String,
    pub(crate) desc: ResourceDesc,
    /// `(initial, final)` state of an imported resource; `None` = transient.
    pub(crate) imported: Option<(State, State)>,
}

pub(crate) type PassFn<'a> = Box<dyn FnOnce(&mut PassContext<'_>) -> fe_rhi::Result<()> + 'a>;

pub(crate) struct PassNode<'a> {
    pub(crate) name: String,
    pub(crate) uses: Vec<(ResourceId, Use)>,
    pub(crate) side_effect: bool,
    pub(crate) execute: Option<PassFn<'a>>,
}

impl fmt::Debug for PassNode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassNode")
            .field("name", &self.name)
            .field("uses", &self.uses)
            .field("side_effect", &self.side_effect)
            .finish_non_exhaustive()
    }
}

/// One frame's passes and resources.
#[derive(Debug, Default)]
pub struct RenderGraph<'a> {
    pub(crate) resources: Vec<ResourceNode>,
    pub(crate) passes: Vec<PassNode<'a>>,
    #[cfg(windows)]
    pub(crate) externals: Vec<Option<External<'a>>>,
}

/// Declares one pass's uses; finish with [`PassBuilder::execute`].
pub struct PassBuilder<'g, 'a> {
    graph: &'g mut RenderGraph<'a>,
    index: usize,
}

impl fmt::Debug for PassBuilder<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassBuilder")
            .field("index", &self.index)
            .finish()
    }
}

impl<'a> PassBuilder<'_, 'a> {
    fn add(self, id: ResourceId, use_: Use) -> Self {
        self.graph.passes[self.index].uses.push((id, use_));
        self
    }

    pub fn texture(self, id: ResourceId, use_: TextureUse) -> Self {
        self.add(id, Use::Texture(use_))
    }

    pub fn buffer(self, id: ResourceId, use_: BufferUse) -> Self {
        self.add(id, Use::Buffer(use_))
    }

    /// The pass matters even if nothing reads its outputs (presenting, readback, capture).
    pub fn side_effect(self) -> Self {
        self.graph.passes[self.index].side_effect = true;
        self
    }

    /// The pass's recording callback (runs only if the pass survives culling).
    pub fn execute(self, f: impl FnOnce(&mut PassContext<'_>) -> fe_rhi::Result<()> + 'a) {
        self.graph.passes[self.index].execute = Some(Box::new(f));
    }

    /// A pass without a callback (barriers only; tests).
    pub fn finish(self) {}
}

impl<'a> RenderGraph<'a> {
    pub fn new() -> RenderGraph<'a> {
        RenderGraph::default()
    }

    fn add_resource(
        &mut self,
        name: &str,
        desc: ResourceDesc,
        imported: Option<(State, State)>,
    ) -> ResourceId {
        let id = ResourceId(self.resources.len() as u32);
        self.resources.push(ResourceNode {
            name: name.to_owned(),
            desc,
            imported,
        });
        #[cfg(windows)]
        self.externals.push(None);
        id
    }

    /// A transient texture: lives from its first to its last use this frame.
    pub fn create_texture(
        &mut self,
        name: &str,
        width: u32,
        height: u32,
        format: Format,
        usage: TextureUsage,
    ) -> ResourceId {
        self.add_resource(
            name,
            ResourceDesc::Texture {
                width,
                height,
                format,
                usage,
            },
            None,
        )
    }

    /// A transient GPU-local buffer.
    pub fn create_buffer(&mut self, name: &str, size: u64) -> ResourceId {
        self.add_resource(name, ResourceDesc::Buffer { size }, None)
    }

    /// An imported resource described only by `desc` (its memory lives outside the graph);
    /// backend-neutral, used by compile tests. Executable graphs import real resources.
    pub fn import_desc(
        &mut self,
        name: &str,
        desc: ResourceDesc,
        initial: State,
        final_state: State,
    ) -> ResourceId {
        self.add_resource(name, desc, Some((initial, final_state)))
    }

    pub fn add_pass(&mut self, name: &str) -> PassBuilder<'_, 'a> {
        self.passes.push(PassNode {
            name: name.to_owned(),
            uses: Vec::new(),
            side_effect: false,
            execute: None,
        });
        let index = self.passes.len() - 1;
        PassBuilder { graph: self, index }
    }

    pub fn resource_name(&self, id: ResourceId) -> &str {
        &self.resources[id.index()].name
    }

    /// Compiles the graph (no GPU work).
    pub fn compile(&self, oracle: &dyn PlacementOracle) -> Result<CompiledGraph, GraphError> {
        compile(self, oracle)
    }
}

/// A state transition before a pass (or at the end of the graph).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Barrier {
    pub resource: ResourceId,
    pub before: State,
    pub after: State,
    /// First use of a transient: its memory may have held another resource, so the barrier
    /// waits for all earlier work and discards the old contents.
    pub aliasing: bool,
}

/// A pass that survived culling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledPass {
    /// Index into the graph's passes.
    pub index: usize,
    pub name: String,
    pub barriers: Vec<Barrier>,
    pub uses: Vec<(ResourceId, Use)>,
}

/// Where a transient lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub slot: usize,
    pub requirements: Requirements,
}

/// What compilation decided about one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledResource {
    pub name: String,
    pub desc: ResourceDesc,
    pub imported: bool,
    /// First and last surviving pass (position in [`CompiledGraph::passes`]) that uses it.
    pub first: Option<usize>,
    pub last: Option<usize>,
    pub placement: Option<Placement>,
}

/// A memory slot shared by transients with disjoint lifetimes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub category: HeapCategory,
    pub size: u64,
    pub alignment: u64,
    /// In order of use.
    pub occupants: Vec<ResourceId>,
}

/// The result of [`RenderGraph::compile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledGraph {
    pub passes: Vec<CompiledPass>,
    pub culled: Vec<String>,
    pub resources: Vec<CompiledResource>,
    pub slots: Vec<Slot>,
    /// Imported resources returning to their final state.
    pub final_barriers: Vec<Barrier>,
}

fn undefined(desc: &ResourceDesc) -> State {
    if desc.is_texture() {
        State::Texture(TextureLayout::Undefined)
    } else {
        State::Buffer(BufferAccess::None)
    }
}

fn compile(
    graph: &RenderGraph<'_>,
    oracle: &dyn PlacementOracle,
) -> Result<CompiledGraph, GraphError> {
    // Per-pass validation: kinds match, one use per resource.
    let mut uses_per_pass: Vec<Vec<(ResourceId, Use)>> = Vec::with_capacity(graph.passes.len());
    for pass in &graph.passes {
        let mut uses: Vec<(ResourceId, Use)> = Vec::new();
        for &(id, use_) in &pass.uses {
            let node = &graph.resources[id.index()];
            let kind_ok = matches!(use_, Use::Texture(_)) == node.desc.is_texture();
            if !kind_ok {
                return Err(GraphError::WrongKind {
                    pass: pass.name.clone(),
                    resource: node.name.clone(),
                });
            }
            let allowed = match (use_, node.desc) {
                (Use::Texture(TextureUse::RenderTarget), ResourceDesc::Texture { usage, .. }) => {
                    usage.render_target
                }
                (Use::Texture(TextureUse::Sampled), ResourceDesc::Texture { usage, .. }) => {
                    usage.sampled
                }
                (Use::Texture(TextureUse::Storage), ResourceDesc::Texture { usage, .. }) => {
                    usage.storage
                }
                (Use::Texture(TextureUse::DepthWrite), ResourceDesc::Texture { usage, .. }) => {
                    usage.depth_stencil
                }
                _ => true,
            };
            if !allowed {
                return Err(GraphError::UsageNotAllowed {
                    pass: pass.name.clone(),
                    resource: node.name.clone(),
                });
            }
            match uses.iter().find(|(r, _)| *r == id) {
                Some((_, existing)) if *existing != use_ => {
                    return Err(GraphError::ConflictingUse {
                        pass: pass.name.clone(),
                        resource: node.name.clone(),
                    });
                }
                Some(_) => {}
                None => uses.push((id, use_)),
            }
        }
        uses_per_pass.push(uses);
    }

    // Culling, backwards: a pass is needed if it has side effects, writes an imported
    // resource, or writes a resource a later needed pass uses.
    let mut needed = vec![false; graph.passes.len()];
    let mut live: HashSet<ResourceId> = HashSet::new();
    for (i, pass) in graph.passes.iter().enumerate().rev() {
        let uses = &uses_per_pass[i];
        let writes_output = uses
            .iter()
            .any(|(id, u)| u.writes() && graph.resources[id.index()].imported.is_some());
        let feeds_live = uses.iter().any(|(id, u)| u.writes() && live.contains(id));
        if pass.side_effect || writes_output || feeds_live {
            needed[i] = true;
            live.extend(uses.iter().map(|(id, _)| *id));
        }
    }

    // States, barriers and lifetimes over the surviving passes, in declaration order.
    let mut state: Vec<Option<State>> = graph
        .resources
        .iter()
        .map(|r| r.imported.map(|(initial, _)| initial))
        .collect();
    let mut last_wrote_unordered = vec![false; graph.resources.len()];
    let mut first = vec![None; graph.resources.len()];
    let mut last = vec![None; graph.resources.len()];
    let mut passes = Vec::new();
    let mut culled = Vec::new();
    for (i, pass) in graph.passes.iter().enumerate() {
        if !needed[i] {
            culled.push(pass.name.clone());
            continue;
        }
        let position = passes.len();
        let mut barriers = Vec::new();
        for &(id, use_) in &uses_per_pass[i] {
            let node = &graph.resources[id.index()];
            let required = use_.state();
            match state[id.index()] {
                None => {
                    if !use_.writes() {
                        return Err(GraphError::ReadBeforeWrite {
                            pass: pass.name.clone(),
                            resource: node.name.clone(),
                        });
                    }
                    barriers.push(Barrier {
                        resource: id,
                        before: undefined(&node.desc),
                        after: required,
                        aliasing: true,
                    });
                }
                Some(current) if current != required => barriers.push(Barrier {
                    resource: id,
                    before: current,
                    after: required,
                    aliasing: false,
                }),
                Some(current) => {
                    // Same state: dependent unordered (UAV) accesses still need ordering.
                    if use_.is_unordered() && (last_wrote_unordered[id.index()] || use_.writes()) {
                        barriers.push(Barrier {
                            resource: id,
                            before: current,
                            after: current,
                            aliasing: false,
                        });
                    }
                }
            }
            state[id.index()] = Some(required);
            last_wrote_unordered[id.index()] = use_.is_unordered() && use_.writes();
            first[id.index()].get_or_insert(position);
            last[id.index()] = Some(position);
        }
        passes.push(CompiledPass {
            index: i,
            name: pass.name.clone(),
            barriers,
            uses: uses_per_pass[i].clone(),
        });
    }

    let final_barriers = graph
        .resources
        .iter()
        .enumerate()
        .filter_map(|(i, node)| {
            let (_, final_state) = node.imported?;
            let current = state[i]?;
            (current != final_state).then_some(Barrier {
                resource: ResourceId(i as u32),
                before: current,
                after: final_state,
                aliasing: false,
            })
        })
        .collect();

    // Transient placement: greedy interval packing per heap category, in order of first use.
    let mut order: Vec<usize> = (0..graph.resources.len())
        .filter(|&i| graph.resources[i].imported.is_none() && first[i].is_some())
        .collect();
    order.sort_by_key(|&i| (first[i], i));
    let mut slots: Vec<Slot> = Vec::new();
    let mut slot_free_after: Vec<usize> = Vec::new();
    let mut placements: Vec<Option<Placement>> = vec![None; graph.resources.len()];
    for i in order {
        let req = oracle.requirements(&graph.resources[i].desc);
        let (start, end) = (first[i].expect("used"), last[i].expect("used"));
        // Prefer a free slot that already fits (smallest), else grow the largest free one.
        let candidates: Vec<usize> = (0..slots.len())
            .filter(|&s| slots[s].category == req.category && slot_free_after[s] < start)
            .collect();
        let fitting = candidates
            .iter()
            .copied()
            .filter(|&s| slots[s].size >= req.size)
            .min_by_key(|&s| (slots[s].size, s));
        let chosen = fitting.or_else(|| {
            candidates
                .iter()
                .copied()
                .max_by_key(|&s| (slots[s].size, s))
        });
        let slot = match chosen {
            Some(s) => {
                slots[s].size = slots[s].size.max(req.size);
                slots[s].alignment = slots[s].alignment.max(req.alignment);
                s
            }
            None => {
                slots.push(Slot {
                    category: req.category,
                    size: req.size,
                    alignment: req.alignment,
                    occupants: Vec::new(),
                });
                slot_free_after.push(0);
                slots.len() - 1
            }
        };
        slots[slot].occupants.push(ResourceId(i as u32));
        slot_free_after[slot] = end;
        placements[i] = Some(Placement {
            slot,
            requirements: req,
        });
    }

    let resources = graph
        .resources
        .iter()
        .enumerate()
        .map(|(i, node)| CompiledResource {
            name: node.name.clone(),
            desc: node.desc,
            imported: node.imported.is_some(),
            first: first[i],
            last: last[i],
            placement: placements[i],
        })
        .collect();
    Ok(CompiledGraph {
        passes,
        culled,
        resources,
        slots,
        final_barriers,
    })
}

impl CompiledGraph {
    /// Bytes of transient memory with aliasing (sum of slot sizes).
    pub fn transient_bytes(&self) -> u64 {
        self.slots.iter().map(|s| s.size).sum()
    }

    /// Bytes the transients would need without aliasing.
    pub fn unaliased_bytes(&self) -> u64 {
        self.resources
            .iter()
            .filter_map(|r| r.placement.map(|p| p.requirements.size))
            .sum()
    }

    fn barrier_json(&self, b: &Barrier) -> serde_json::Value {
        serde_json::json!({
            "resource": self.resources[b.resource.index()].name,
            "before": b.before.to_string(),
            "after": b.after.to_string(),
            "aliasing": b.aliasing,
        })
    }

    /// The frame description of the native GPU capture (D-025): passes with their uses and
    /// barriers, resources with descriptions and lifetimes, and transient memory slots.
    pub fn manifest(&self) -> serde_json::Value {
        let passes: Vec<serde_json::Value> = self
            .passes
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.name,
                    "uses": p.uses.iter().map(|(id, u)| serde_json::json!({
                        "resource": self.resources[id.index()].name,
                        "use": u.label(),
                        "writes": u.writes(),
                    })).collect::<Vec<_>>(),
                    "barriers": p.barriers.iter().map(|b| self.barrier_json(b)).collect::<Vec<_>>(),
                })
            })
            .collect();
        let resources: Vec<serde_json::Value> = self
            .resources
            .iter()
            .map(|r| {
                let desc = match r.desc {
                    ResourceDesc::Texture {
                        width,
                        height,
                        format,
                        usage,
                    } => serde_json::json!({
                        "kind": "texture", "width": width, "height": height,
                        "format": format, "render_target": usage.render_target,
                        "storage": usage.storage, "sampled": usage.sampled,
                        "depth_stencil": usage.depth_stencil,
                    }),
                    ResourceDesc::Buffer { size } => {
                        serde_json::json!({ "kind": "buffer", "size": size })
                    }
                };
                serde_json::json!({
                    "name": r.name,
                    "desc": desc,
                    "imported": r.imported,
                    "first_pass": r.first.map(|i| &self.passes[i].name),
                    "last_pass": r.last.map(|i| &self.passes[i].name),
                    "slot": r.placement.map(|p| p.slot),
                    "bytes": r.placement.map(|p| p.requirements.size),
                })
            })
            .collect();
        serde_json::json!({
            "passes": passes,
            "culled": self.culled,
            "resources": resources,
            "slots": self.slots.iter().map(|s| serde_json::json!({
                "category": s.category,
                "bytes": s.size,
                "occupants": s.occupants.iter().map(|id| &self.resources[id.index()].name).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "final_barriers": self.final_barriers.iter().map(|b| self.barrier_json(b)).collect::<Vec<_>>(),
            "memory": {
                "transient_bytes": self.transient_bytes(),
                "unaliased_bytes": self.unaliased_bytes(),
            },
        })
    }
}
