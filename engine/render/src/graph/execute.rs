//! Executing a compiled render graph on D3D12: transient resources placed in aliased heaps,
//! the compiled barriers, per-pass PIX events and GPU timings, and the native GPU capture
//! (D-025: every resource read back after its last use, plus the frame manifest).

use std::path::{Path, PathBuf};

use fe_platform::Image;
use fe_rhi::{BufferAccess, BufferView, Format, MemoryKind, Result, RhiError, TextureLayout};
use fe_rhi_d3d12::{
    Buffer, CommandList, DepthStencilView, Descriptor, Device, Footprint, RenderTargetView,
    Texture, TransientHeap,
};

use super::{
    BufferUse, CompiledGraph, PlacementOracle, RenderGraph, ResourceDesc, ResourceId, State,
    TextureUse, Use,
};
use crate::profiler::GpuProfiler;

/// Frames a cached transient may stay unused before it is released.
const EVICT_AFTER_FRAMES: u64 = 8;

/// A resource the graph uses but does not own.
#[derive(Debug, Clone, Copy)]
pub enum External<'a> {
    Texture {
        texture: &'a Texture,
        rtv: Option<&'a RenderTargetView>,
        dsv: Option<&'a DepthStencilView>,
    },
    Buffer(&'a Buffer),
}

/// Placement requirements from the device.
#[derive(Debug, Clone, Copy)]
pub struct DeviceOracle<'d>(pub &'d Device);

impl PlacementOracle for DeviceOracle<'_> {
    fn requirements(&self, desc: &ResourceDesc) -> fe_rhi::Requirements {
        match *desc {
            ResourceDesc::Texture {
                width,
                height,
                format,
                usage,
            } => self.0.texture_requirements(width, height, format, usage),
            ResourceDesc::Buffer { size } => self.0.buffer_requirements(size),
        }
    }
}

impl<'a> RenderGraph<'a> {
    /// Imports a texture in `initial` layout; the graph leaves it in `final_layout`. An RTV is
    /// needed if a pass renders to it.
    pub fn import_texture(
        &mut self,
        name: &str,
        texture: &'a Texture,
        rtv: Option<&'a RenderTargetView>,
        initial: TextureLayout,
        final_layout: TextureLayout,
    ) -> ResourceId {
        let (width, height) = texture.size();
        let id = self.import_desc(
            name,
            ResourceDesc::Texture {
                width,
                height,
                format: texture.format(),
                usage: texture.usage(),
            },
            State::Texture(initial),
            State::Texture(final_layout),
        );
        self.externals[id.index()] = Some(External::Texture {
            texture,
            rtv,
            dsv: None,
        });
        id
    }

    /// Imports a depth texture (kept across frames, e.g. a shadow map cache) with the view
    /// passes that declare it `DepthWrite` render to.
    pub fn import_depth_texture(
        &mut self,
        name: &str,
        texture: &'a Texture,
        dsv: &'a DepthStencilView,
        initial: TextureLayout,
        final_layout: TextureLayout,
    ) -> ResourceId {
        let id = self.import_texture(name, texture, None, initial, final_layout);
        self.externals[id.index()] = Some(External::Texture {
            texture,
            rtv: None,
            dsv: Some(dsv),
        });
        id
    }

    /// Imports a buffer in `initial` access; the graph leaves it in `final_access`.
    pub fn import_buffer(
        &mut self,
        name: &str,
        buffer: &'a Buffer,
        initial: BufferAccess,
        final_access: BufferAccess,
    ) -> ResourceId {
        let id = self.import_desc(
            name,
            ResourceDesc::Buffer {
                size: buffer.size(),
            },
            State::Buffer(initial),
            State::Buffer(final_access),
        );
        self.externals[id.index()] = Some(External::Buffer(buffer));
        id
    }

    /// Compiles and records the graph into `cmd`. Passes are timed by `profiler` (if given)
    /// and wrapped in PIX events. With `capture`, every resource is also copied for readback
    /// after its last use; call [`PendingCapture::write`] once the GPU has finished `cmd`.
    pub fn execute(
        mut self,
        device: &Device,
        cmd: &mut CommandList,
        pool: &mut TransientPool,
        mut profiler: Option<&mut GpuProfiler>,
        capture: bool,
    ) -> Result<Executed> {
        fe_core::profile_scope!("render graph");
        let compiled = self
            .compile(&DeviceOracle(device))
            .map_err(|e| RhiError::InvalidUsage(format!("render graph: {e}")))?;
        pool.prepare(device, &compiled)?;
        let mut views = FrameViews::default();
        bind_views(device, &self, &compiled, pool, &mut views)?;
        let mut pending = capture.then(|| PendingCapture {
            manifest: compiled.manifest(),
            items: Vec::new(),
        });

        let mut passes = std::mem::take(&mut self.passes);
        for (position, pass) in compiled.passes.iter().enumerate() {
            match profiler.as_deref_mut() {
                Some(p) => p.begin(cmd, &pass.name),
                None => cmd.begin_event(&pass.name),
            }
            for barrier in &pass.barriers {
                record_barrier(cmd, &self, pool, barrier);
            }
            if let Some(callback) = passes[pass.index].execute.take() {
                let mut ctx = PassContext {
                    cmd: &mut *cmd,
                    device,
                    res: Resources {
                        graph: &self,
                        pool: &*pool,
                        views: &views,
                    },
                    pass: &pass.name,
                };
                callback(&mut ctx)?;
            }
            match profiler.as_deref_mut() {
                Some(p) => p.end(cmd),
                None => cmd.end_event(),
            }
            if let Some(pending) = &mut pending {
                for (id, use_) in &pass.uses {
                    if compiled.resources[id.index()].last == Some(position) {
                        pending.copy(device, cmd, &self, pool, *id, use_.state(), &pass.name)?;
                    }
                }
            }
        }
        for barrier in &compiled.final_barriers {
            record_barrier(cmd, &self, pool, barrier);
        }
        pool.end_frame();
        Ok(Executed {
            compiled,
            capture: pending,
            views,
        })
    }
}

/// What [`RenderGraph::execute`] recorded. Keep it until the command list is submitted (it
/// holds per-frame descriptors of imported resources).
#[derive(Debug)]
pub struct Executed {
    pub compiled: CompiledGraph,
    /// Readbacks of a capture; write them once the GPU has finished.
    pub capture: Option<PendingCapture>,
    #[allow(
        dead_code,
        reason = "keeps per-frame descriptors alive until submission"
    )]
    views: FrameViews,
}

/// Descriptors for imported resources, created per frame.
#[derive(Debug, Default)]
struct FrameViews {
    /// (resource, use, descriptor) for SRV/UAV uses of imported resources.
    imported: Vec<(ResourceId, Use, Descriptor)>,
}

/// A transient resource placed in a slot heap, with its views.
#[derive(Debug)]
struct Entry {
    slot: usize,
    heap_generation: u64,
    desc: ResourceDesc,
    resource: Resource,
    rtv: Option<RenderTargetView>,
    dsv: Option<DepthStencilView>,
    srv: Option<Descriptor>,
    uav: Option<Descriptor>,
    buffer_views: Vec<(BufferUse, Descriptor)>,
    last_frame: u64,
}

#[derive(Debug)]
enum Resource {
    Texture(Texture),
    Buffer(Buffer),
}

#[derive(Debug)]
struct PoolHeap {
    heap: TransientHeap,
    generation: u64,
}

/// Transient memory and resources reused across frames: one heap per compiled memory slot,
/// and placed resources (with views) cached by slot and description.
#[derive(Debug, Default)]
pub struct TransientPool {
    heaps: Vec<Option<PoolHeap>>,
    entries: Vec<Entry>,
    /// Entry index per graph resource for the frame being recorded.
    bound: Vec<Option<usize>>,
    frame: u64,
    generations: u64,
}

impl TransientPool {
    pub fn new() -> TransientPool {
        TransientPool::default()
    }

    /// Bytes of transient heap memory held.
    pub fn heap_bytes(&self) -> u64 {
        self.heaps.iter().flatten().map(|h| h.heap.size()).sum()
    }

    /// Placed resources cached.
    pub fn cached_resources(&self) -> usize {
        self.entries.len()
    }

    fn prepare(&mut self, device: &Device, compiled: &CompiledGraph) -> Result<()> {
        self.frame += 1;
        if self.heaps.len() < compiled.slots.len() {
            self.heaps.resize_with(compiled.slots.len(), || None);
        }
        for (index, slot) in compiled.slots.iter().enumerate() {
            let fits = self.heaps[index]
                .as_ref()
                .is_some_and(|h| h.heap.category() == slot.category && h.heap.size() >= slot.size);
            if !fits {
                // Dropping the old heap (and its resources below) releases them once the GPU
                // is done with them.
                self.generations += 1;
                let size = slot.size.next_multiple_of(65_536);
                let heap = device.create_transient_heap(
                    size,
                    slot.category,
                    &format!("fe.graph.slot{index}"),
                )?;
                self.heaps[index] = Some(PoolHeap {
                    heap,
                    generation: self.generations,
                });
                tracing::debug!(slot = index, bytes = size, category = ?slot.category, "transient heap");
            }
        }
        // Drop entries whose heap was replaced.
        let heaps = &self.heaps;
        self.entries.retain(|e| {
            heaps
                .get(e.slot)
                .and_then(Option::as_ref)
                .is_some_and(|h| h.generation == e.heap_generation)
        });

        self.bound = vec![None; compiled.resources.len()];
        for (id, resource) in compiled.resources.iter().enumerate() {
            let Some(placement) = resource.placement else {
                continue;
            };
            let heap = self.heaps[placement.slot].as_ref().expect("prepared");
            // Transients of one slot with the same description share one placed resource
            // (their lifetimes are disjoint; each first use is still an aliasing barrier).
            let existing = self.entries.iter().position(|e| {
                e.slot == placement.slot
                    && e.heap_generation == heap.generation
                    && e.desc == resource.desc
            });
            let index = match existing {
                Some(i) => i,
                None => {
                    let name = format!("fe.graph.{}", resource.name);
                    let created = match resource.desc {
                        ResourceDesc::Texture {
                            width,
                            height,
                            format,
                            usage,
                        } => Resource::Texture(device.create_aliased_texture(
                            &heap.heap, 0, width, height, format, usage, &name,
                        )?),
                        ResourceDesc::Buffer { size } => Resource::Buffer(
                            device.create_aliased_buffer(&heap.heap, 0, size, &name)?,
                        ),
                    };
                    self.entries.push(Entry {
                        slot: placement.slot,
                        heap_generation: heap.generation,
                        desc: resource.desc,
                        resource: created,
                        rtv: None,
                        dsv: None,
                        srv: None,
                        uav: None,
                        buffer_views: Vec::new(),
                        last_frame: self.frame,
                    });
                    self.entries.len() - 1
                }
            };
            self.entries[index].last_frame = self.frame;
            self.bound[id] = Some(index);
        }
        Ok(())
    }

    fn end_frame(&mut self) {
        let frame = self.frame;
        // Released once the GPU is done (deferred destruction).
        self.bound.clear();
        self.entries
            .retain(|e| frame - e.last_frame <= EVICT_AFTER_FRAMES);
    }

    /// Releases all cached heaps and resources (after a resize, for example).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.heaps.clear();
        self.bound.clear();
    }

    fn entry(&self, id: ResourceId) -> Option<&Entry> {
        self.bound
            .get(id.index())
            .copied()
            .flatten()
            .map(|i| &self.entries[i])
    }

    fn entry_mut(&mut self, id: ResourceId) -> Option<&mut Entry> {
        let index = self.bound.get(id.index()).copied().flatten()?;
        Some(&mut self.entries[index])
    }
}

/// The texture of a resource (transient or imported).
fn texture<'r>(
    graph: &'r RenderGraph<'_>,
    pool: &'r TransientPool,
    id: ResourceId,
) -> Option<&'r Texture> {
    match graph.externals[id.index()] {
        Some(External::Texture { texture, .. }) => Some(texture),
        Some(External::Buffer(_)) => None,
        None => match &pool.entry(id)?.resource {
            Resource::Texture(t) => Some(t),
            Resource::Buffer(_) => None,
        },
    }
}

fn buffer<'r>(
    graph: &'r RenderGraph<'_>,
    pool: &'r TransientPool,
    id: ResourceId,
) -> Option<&'r Buffer> {
    match graph.externals[id.index()] {
        Some(External::Buffer(buffer)) => Some(buffer),
        Some(External::Texture { .. }) => None,
        None => match &pool.entry(id)?.resource {
            Resource::Buffer(b) => Some(b),
            Resource::Texture(_) => None,
        },
    }
}

fn not_executable(graph: &RenderGraph<'_>, id: ResourceId) -> RhiError {
    RhiError::InvalidUsage(format!(
        "render graph resource '{}' has no GPU resource (imported by description only)",
        graph.resource_name(id)
    ))
}

/// Creates every view the surviving passes use.
fn bind_views(
    device: &Device,
    graph: &RenderGraph<'_>,
    compiled: &CompiledGraph,
    pool: &mut TransientPool,
    views: &mut FrameViews,
) -> Result<()> {
    for pass in &compiled.passes {
        for &(id, use_) in &pass.uses {
            let imported = compiled.resources[id.index()].imported;
            if imported {
                match (graph.externals[id.index()], use_) {
                    (None, _) => return Err(not_executable(graph, id)),
                    (
                        Some(External::Texture { rtv, .. }),
                        Use::Texture(TextureUse::RenderTarget),
                    ) => {
                        if rtv.is_none() {
                            return Err(RhiError::InvalidUsage(format!(
                                "pass '{}' renders to imported '{}' without a render target view",
                                pass.name,
                                graph.resource_name(id)
                            )));
                        }
                    }
                    (Some(External::Texture { dsv, .. }), Use::Texture(TextureUse::DepthWrite)) => {
                        if dsv.is_none() {
                            return Err(RhiError::InvalidUsage(format!(
                                "pass '{}' writes depth to imported '{}' without a depth view",
                                pass.name,
                                graph.resource_name(id)
                            )));
                        }
                    }
                    (Some(External::Texture { texture, .. }), Use::Texture(t)) => {
                        let descriptor = match t {
                            TextureUse::Sampled => Some(device.create_texture_srv(texture)?),
                            TextureUse::Storage => Some(device.create_texture_uav(texture)?),
                            _ => None,
                        };
                        if let Some(d) = descriptor
                            && !views
                                .imported
                                .iter()
                                .any(|(r, u, _)| *r == id && *u == use_)
                        {
                            views.imported.push((id, use_, d));
                        }
                    }
                    (Some(External::Buffer(buffer)), Use::Buffer(b)) => {
                        let descriptor = match b {
                            BufferUse::ShaderRead(view) => {
                                Some(device.create_buffer_srv(buffer, view)?)
                            }
                            BufferUse::Storage(view) => {
                                Some(device.create_buffer_uav(buffer, view)?)
                            }
                            _ => None,
                        };
                        if let Some(d) = descriptor
                            && !views
                                .imported
                                .iter()
                                .any(|(r, u, _)| *r == id && *u == use_)
                        {
                            views.imported.push((id, use_, d));
                        }
                    }
                    _ => unreachable!("use kinds are validated by compile"),
                }
                continue;
            }
            let entry = pool.entry_mut(id).expect("transients are bound by prepare");
            match (&entry.resource, use_) {
                (Resource::Texture(t), Use::Texture(TextureUse::RenderTarget))
                    if entry.rtv.is_none() =>
                {
                    entry.rtv = Some(device.create_render_target_view(t)?);
                }
                (Resource::Texture(t), Use::Texture(TextureUse::DepthWrite))
                    if entry.dsv.is_none() =>
                {
                    entry.dsv = Some(device.create_depth_stencil_view(t)?);
                }
                (Resource::Texture(t), Use::Texture(TextureUse::Sampled))
                    if entry.srv.is_none() =>
                {
                    entry.srv = Some(device.create_texture_srv(t)?);
                }
                (Resource::Texture(t), Use::Texture(TextureUse::Storage))
                    if entry.uav.is_none() =>
                {
                    entry.uav = Some(device.create_texture_uav(t)?);
                }
                (
                    Resource::Buffer(b),
                    Use::Buffer(u @ (BufferUse::ShaderRead(_) | BufferUse::Storage(_))),
                ) if !entry
                    .buffer_views
                    .iter()
                    .any(|(existing, _)| *existing == u) =>
                {
                    let descriptor = match u {
                        BufferUse::ShaderRead(view) => device.create_buffer_srv(b, view)?,
                        BufferUse::Storage(view) => device.create_buffer_uav(b, view)?,
                        _ => unreachable!(),
                    };
                    entry.buffer_views.push((u, descriptor));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn record_barrier(
    cmd: &mut CommandList,
    graph: &RenderGraph<'_>,
    pool: &TransientPool,
    barrier: &super::Barrier,
) {
    let id = barrier.resource;
    match (barrier.before, barrier.after) {
        (State::Texture(before), State::Texture(after)) => {
            let t = texture(graph, pool, id).expect("bound texture");
            if barrier.aliasing {
                cmd.texture_barrier_aliased(t, after);
            } else {
                cmd.texture_barrier(t, before, after);
            }
        }
        (State::Buffer(before), State::Buffer(after)) => {
            let b = buffer(graph, pool, id).expect("bound buffer");
            if barrier.aliasing {
                cmd.buffer_barrier_aliased(b, after);
            } else {
                cmd.buffer_barrier(b, before, after);
            }
        }
        _ => unreachable!("barrier states are of one kind"),
    }
}

/// What a pass callback records with: its command list and the frame's resources.
#[derive(Debug)]
pub struct PassContext<'c> {
    pub cmd: &'c mut CommandList,
    pub device: &'c Device,
    /// The graph's resources and the views this pass declared.
    pub res: Resources<'c>,
    /// The pass's name.
    pub pass: &'c str,
}

/// Resource lookups for a pass (separate from the command list, so both can be borrowed).
pub struct Resources<'c> {
    graph: &'c RenderGraph<'c>,
    pool: &'c TransientPool,
    views: &'c FrameViews,
}

impl std::fmt::Debug for Resources<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resources").finish_non_exhaustive()
    }
}

impl Resources<'_> {
    pub fn texture(&self, id: ResourceId) -> &Texture {
        texture(self.graph, self.pool, id).expect("a texture resource of this graph")
    }

    pub fn buffer(&self, id: ResourceId) -> &Buffer {
        buffer(self.graph, self.pool, id).expect("a buffer resource of this graph")
    }

    /// The render target view of a texture this pass declared as `RenderTarget`.
    pub fn rtv(&self, id: ResourceId) -> &RenderTargetView {
        match self.graph.externals[id.index()] {
            Some(External::Texture { rtv: Some(rtv), .. }) => rtv,
            _ => self
                .pool
                .entry(id)
                .and_then(|e| e.rtv.as_ref())
                .expect("declared as a render target"),
        }
    }

    /// The depth-stencil view of a texture this pass declared as `DepthWrite` (a transient, or
    /// one imported with [`RenderGraph::import_depth_texture`]).
    pub fn dsv(&self, id: ResourceId) -> &DepthStencilView {
        match self.graph.externals[id.index()] {
            Some(External::Texture { dsv: Some(dsv), .. }) => dsv,
            _ => self
                .pool
                .entry(id)
                .and_then(|e| e.dsv.as_ref())
                .expect("declared as DepthWrite"),
        }
    }

    fn descriptor(&self, id: ResourceId, use_: Use) -> u32 {
        if let Some((_, _, d)) = self
            .views
            .imported
            .iter()
            .find(|(r, u, _)| *r == id && *u == use_)
        {
            return d.index();
        }
        let entry = self.pool.entry(id).expect("declared by this pass");
        let descriptor = match use_ {
            Use::Texture(TextureUse::Sampled) => entry.srv.as_ref(),
            Use::Texture(TextureUse::Storage) => entry.uav.as_ref(),
            Use::Buffer(b) => entry
                .buffer_views
                .iter()
                .find(|(u, _)| *u == b)
                .map(|(_, d)| d),
            _ => None,
        };
        descriptor.expect("view declared by this pass").index()
    }

    /// Bindless index of a texture's SRV (declared `Sampled`).
    pub fn srv(&self, id: ResourceId) -> u32 {
        self.descriptor(id, Use::Texture(TextureUse::Sampled))
    }

    /// Bindless index of a texture's UAV (declared `Storage`).
    pub fn uav(&self, id: ResourceId) -> u32 {
        self.descriptor(id, Use::Texture(TextureUse::Storage))
    }

    /// Bindless index of a buffer SRV (declared `ShaderRead(view)`).
    pub fn buffer_srv(&self, id: ResourceId, view: BufferView) -> u32 {
        self.descriptor(id, Use::Buffer(BufferUse::ShaderRead(view)))
    }

    /// Bindless index of a buffer UAV (declared `Storage(view)`).
    pub fn buffer_uav(&self, id: ResourceId, view: BufferView) -> u32 {
        self.descriptor(id, Use::Buffer(BufferUse::Storage(view)))
    }
}

#[derive(Debug)]
enum Readback {
    Texture {
        buffer: Buffer,
        footprint: Footprint,
        width: u32,
        height: u32,
        format: Format,
    },
    Buffer {
        buffer: Buffer,
        size: u64,
    },
}

#[derive(Debug)]
struct CaptureItem {
    resource: String,
    after_pass: String,
    readback: Readback,
}

/// A native GPU capture (D-025) whose readbacks the GPU still has to finish.
#[derive(Debug)]
pub struct PendingCapture {
    manifest: serde_json::Value,
    items: Vec<CaptureItem>,
}

/// What [`PendingCapture::write`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureReport {
    pub dir: PathBuf,
    pub manifest: PathBuf,
    pub files: Vec<PathBuf>,
}

/// Float textures as linear EXR images: RGBA (exact `HALF` for 16-bit floats) or one channel
/// (`Y`) for depth and `R32Float`.
fn float_image(
    format: Format,
    rows: &[&[u8]],
    width: u32,
    height: u32,
) -> Option<(fe_platform::exr::ImageF32, fe_platform::exr::ExrPixel)> {
    use fe_platform::exr::{ExrPixel, ImageF32, f16_to_f32};
    let f32s = || -> Vec<f32> {
        rows.iter()
            .flat_map(|r| r.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)))
            .collect()
    };
    match format {
        Format::Rgba16Float => {
            let data = rows
                .iter()
                .flat_map(|r| {
                    r.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| f16_to_f32(u16::from_le_bytes(*b)))
                })
                .collect();
            Some((ImageF32::rgba(width, height, data), ExrPixel::Half))
        }
        Format::Rgba32Float => Some((ImageF32::rgba(width, height, f32s()), ExrPixel::Float)),
        Format::R32Float | Format::D32Float => {
            Some((ImageF32::luminance(width, height, f32s()), ExrPixel::Float))
        }
        _ => None,
    }
}

fn file_stem(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl PendingCapture {
    /// Copies resource `id` (in `state`) to a readback buffer and restores `state`.
    #[allow(
        clippy::too_many_arguments,
        reason = "recording context plus the resource"
    )]
    fn copy(
        &mut self,
        device: &Device,
        cmd: &mut CommandList,
        graph: &RenderGraph<'_>,
        pool: &TransientPool,
        id: ResourceId,
        state: State,
        pass: &str,
    ) -> Result<()> {
        let name = graph.resource_name(id).to_owned();
        let readback = match state {
            State::Texture(layout) => {
                let t = texture(graph, pool, id).expect("bound texture");
                let footprint = device.footprint(t);
                let buffer = device.create_buffer(
                    footprint.total_bytes,
                    MemoryKind::Readback,
                    &format!("fe.capture.{name}"),
                )?;
                cmd.texture_barrier(t, layout, TextureLayout::CopySource);
                cmd.copy_texture_to_buffer(t, &buffer, &footprint);
                cmd.texture_barrier(t, TextureLayout::CopySource, layout);
                let (width, height) = t.size();
                Readback::Texture {
                    buffer,
                    footprint,
                    width,
                    height,
                    format: t.format(),
                }
            }
            // Acceleration structures are opaque (and copied only by their own copies).
            State::Buffer(
                BufferAccess::AccelerationStructureWrite | BufferAccess::AccelerationStructureRead,
            ) => return Ok(()),
            State::Buffer(access) => {
                let b = buffer(graph, pool, id).expect("bound buffer");
                let size = b.size();
                let readback = device.create_buffer(
                    size,
                    MemoryKind::Readback,
                    &format!("fe.capture.{name}"),
                )?;
                cmd.buffer_barrier(b, access, BufferAccess::CopySource);
                cmd.copy_buffer(&readback, b, size);
                cmd.buffer_barrier(b, BufferAccess::CopySource, access);
                Readback::Buffer {
                    buffer: readback,
                    size,
                }
            }
        };
        self.items.push(CaptureItem {
            resource: name,
            after_pass: pass.to_owned(),
            readback,
        });
        Ok(())
    }

    /// The frame manifest (passes, barriers, resources, memory) without files.
    pub fn manifest(&self) -> &serde_json::Value {
        &self.manifest
    }

    /// Writes `manifest.json` and one file per resource into `dir`: 8-bit color textures as
    /// PNG, everything else raw (`.bin`, rows tightly packed for textures). `frame` is extra
    /// context recorded in the manifest (adapter, frame number, ...). Call only after the GPU
    /// has finished the captured command list.
    pub fn write(mut self, dir: &Path, frame: serde_json::Value) -> std::io::Result<CaptureReport> {
        std::fs::create_dir_all(dir)?;
        let mut files = Vec::new();
        let mut entries = serde_json::Map::new();
        for item in &self.items {
            let stem = file_stem(&item.resource);
            let (file, extra) = match &item.readback {
                Readback::Texture {
                    buffer,
                    footprint,
                    width,
                    height,
                    format,
                } => {
                    let bytes = buffer.readback();
                    let rows: Vec<&[u8]> = (0..*height as usize)
                        .map(|y| {
                            &bytes[y * footprint.row_pitch as usize..]
                                [..footprint.row_bytes as usize]
                        })
                        .collect();
                    let rgba = match format {
                        Format::Bgra8Unorm => Some(
                            rows.iter()
                                .flat_map(|r| {
                                    r.as_chunks::<4>()
                                        .0
                                        .iter()
                                        .flat_map(|p| [p[2], p[1], p[0], p[3]])
                                })
                                .collect(),
                        ),
                        Format::Rgba8Unorm => Some(rows.concat()),
                        Format::R8Unorm => Some(
                            rows.iter()
                                .flat_map(|r| r.iter().flat_map(|&v| [v, v, v, 255]))
                                .collect(),
                        ),
                        _ => None,
                    };
                    let float = float_image(*format, &rows, *width, *height);
                    match (rgba, float) {
                        (_, Some((image, pixel))) => {
                            let path = dir.join(format!("{stem}.exr"));
                            fe_platform::exr::save(&path, &image, pixel)?;
                            let encoding = match pixel {
                                fe_platform::exr::ExrPixel::Half => "exr-half",
                                fe_platform::exr::ExrPixel::Float => "exr-float",
                            };
                            (
                                path,
                                serde_json::json!({ "encoding": encoding, "linear": true }),
                            )
                        }
                        (Some(rgba), None) => {
                            let path = dir.join(format!("{stem}.png"));
                            Image {
                                width: *width,
                                height: *height,
                                rgba,
                            }
                            .save_png(&path)?;
                            (path, serde_json::json!({ "encoding": "png-rgba8" }))
                        }
                        (None, None) => {
                            let path = dir.join(format!("{stem}.bin"));
                            std::fs::write(&path, rows.concat())?;
                            (
                                path,
                                serde_json::json!({ "encoding": "raw", "row_bytes": footprint.row_bytes, "rows": height }),
                            )
                        }
                    }
                }
                Readback::Buffer { buffer, size } => {
                    let path = dir.join(format!("{stem}.bin"));
                    std::fs::write(&path, &buffer.readback()[..*size as usize])?;
                    (
                        path,
                        serde_json::json!({ "encoding": "raw", "bytes": size }),
                    )
                }
            };
            let mut entry = serde_json::json!({
                "file": file.file_name().map(|f| f.to_string_lossy().into_owned()),
                "after_pass": item.after_pass,
            });
            if let (Some(e), serde_json::Value::Object(extra)) = (entry.as_object_mut(), extra) {
                e.extend(extra);
            }
            entries.insert(item.resource.clone(), entry);
            files.push(file);
        }
        if let Some(resources) = self
            .manifest
            .get_mut("resources")
            .and_then(|r| r.as_array_mut())
        {
            for resource in resources {
                let name = resource
                    .get("name")
                    .and_then(|n| n.as_str())
                    .map(str::to_owned);
                if let (Some(name), Some(obj)) = (name, resource.as_object_mut()) {
                    obj.insert(
                        "capture".to_owned(),
                        entries
                            .get(&name)
                            .cloned()
                            .unwrap_or(serde_json::Value::Null),
                    );
                }
            }
        }
        if let Some(obj) = self.manifest.as_object_mut() {
            obj.insert("format".to_owned(), serde_json::json!("fe-gpu-capture/1"));
            obj.insert("frame".to_owned(), frame);
        }
        let manifest = dir.join("manifest.json");
        let mut text =
            serde_json::to_string_pretty(&self.manifest).map_err(std::io::Error::other)?;
        text.push('\n');
        std::fs::write(&manifest, text)?;
        Ok(CaptureReport {
            dir: dir.to_owned(),
            manifest,
            files,
        })
    }
}
