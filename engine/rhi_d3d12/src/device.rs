//! Instance (factory + process-wide setup), adapter enumeration, device and queues.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use fe_rhi::{
    AdapterInfo, AdapterKind, AdapterSelect, Baseline, Capabilities, DebugLevel, Format,
    InstanceDesc, MemoryKind, QueueKind, RemovedReport, Result, RhiError, TextureUsage, Unmet,
    ValidationCounts, Vendor,
};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_FLAG_NONE, D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE,
    D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC,
    D3D12_COMMAND_QUEUE_FLAG_NONE, D3D12_FENCE_FLAG_NONE, D3D12CreateDevice,
    ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue, ID3D12Device, ID3D12Device4,
    ID3D12Device5, ID3D12Device10, ID3D12Fence, ID3D12GraphicsCommandList7, ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_FLAG3_SOFTWARE, DXGI_CREATE_FACTORY_DEBUG,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter4, IDXGIDevice,
    IDXGIFactory6,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCWSTR};

use crate::caps::query_capabilities;
use crate::command::CommandList;
use crate::debug::{Counters, MessageSink, enable_dred, enable_validation, removed_report};
use crate::descriptors::Descriptors;
use crate::memory::{Memory, MemoryReport};
use crate::pipeline::universal_root_signature;
use crate::resource::{Buffer, BufferKind, Footprint, Texture, footprint};
use crate::swapchain::{Swapchain, SwapchainDesc};
use crate::util::{api, from_wide_buf, set_name};

/// Process-wide setup, done once before the first device.
#[derive(Debug, Clone, Copy)]
struct Setup {
    requested: InstanceDesc,
    debug: DebugLevel,
    dred: bool,
}

static SETUP: OnceLock<Setup> = OnceLock::new();

/// DXGI factory plus the process-wide validation and DRED setup.
#[derive(Debug, Clone)]
pub struct Instance {
    factory: IDXGIFactory6,
    debug: DebugLevel,
    dred: bool,
}

/// An enumerated adapter, with its capabilities if it supports D3D12 at all.
#[derive(Debug)]
pub struct Adapter {
    pub info: AdapterInfo,
    /// `None`: the adapter cannot create a D3D12 device (feature level below 11_0).
    pub caps: Option<Capabilities>,
    raw: IDXGIAdapter4,
    luid: (u32, i32),
    /// The device created to probe capabilities; becomes the real device if selected.
    device: Option<ID3D12Device>,
}

impl Adapter {
    /// Unmet D-003 requirements (one synthetic entry if D3D12 is unsupported).
    pub fn unmet(&self) -> Vec<Unmet> {
        match &self.caps {
            Some(caps) => Baseline::D003.check(caps),
            None => vec![Unmet {
                requirement: "Direct3D 12",
                required: "feature level 11_0+".to_owned(),
                found: "no D3D12 device".to_owned(),
            }],
        }
    }

    /// JSON report: adapter, capabilities and the D-003 verdict.
    pub fn report(&self) -> serde_json::Value {
        let unmet = self.unmet();
        serde_json::json!({
            "adapter": self.info,
            "capabilities": self.caps,
            "meets_baseline": unmet.is_empty(),
            "unmet": unmet,
        })
    }
}

impl Instance {
    /// Creates the factory. The first call in a process configures validation and DRED; later
    /// calls reuse that configuration (D3D12 cannot change it once a device exists) and warn
    /// if they asked for something else.
    pub fn new(desc: InstanceDesc) -> Result<Instance> {
        let setup = *SETUP.get_or_init(|| Setup {
            requested: desc,
            debug: enable_validation(desc.debug),
            dred: desc.dred && enable_dred(),
        });
        if setup.requested != desc {
            tracing::warn!(
                requested = ?desc,
                active = ?setup.requested,
                "GPU validation/DRED were already configured for this process; keeping them"
            );
        }
        let flags = if setup.debug == DebugLevel::Off {
            DXGI_CREATE_FACTORY_FLAGS(0)
        } else {
            DXGI_CREATE_FACTORY_DEBUG
        };
        // SAFETY: plain factory creation.
        let factory = unsafe { CreateDXGIFactory2::<IDXGIFactory6>(flags) }
            .or_else(|_| {
                // The DXGI debug component may be missing even if the D3D12 layer exists.
                // SAFETY: as above.
                unsafe { CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0)) }
            })
            .map_err(api("CreateDXGIFactory2"))?;
        Ok(Instance {
            factory,
            debug: setup.debug,
            dred: setup.dred,
        })
    }

    /// Active validation level (may be lower than requested if the debug layer is missing).
    pub fn debug_level(&self) -> DebugLevel {
        self.debug
    }

    pub fn dred(&self) -> bool {
        self.dred
    }

    /// All adapters, high-performance first, each probed for its capabilities.
    pub fn adapters(&self) -> Result<Vec<Adapter>> {
        let mut adapters = Vec::new();
        for index in 0.. {
            // SAFETY: enumeration ends with DXGI_ERROR_NOT_FOUND.
            let Ok(raw) = (unsafe {
                self.factory.EnumAdapterByGpuPreference::<IDXGIAdapter4>(
                    index,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
            }) else {
                break;
            };
            adapters.push(probe(raw, index)?);
        }
        Ok(adapters)
    }

    /// The WARP software adapter (enumeration index if it is also in [`Instance::adapters`]).
    pub fn warp_adapter(&self) -> Result<Adapter> {
        // SAFETY: plain query.
        let raw = unsafe { self.factory.EnumWarpAdapter::<IDXGIAdapter4>() }
            .map_err(api("IDXGIFactory4::EnumWarpAdapter"))?;
        let mut adapter = probe(raw, u32::MAX)?;
        if let Some(listed) = self
            .adapters()?
            .into_iter()
            .find(|a| a.luid == adapter.luid)
        {
            adapter.info.index = listed.info.index;
        }
        Ok(adapter)
    }

    /// Picks an adapter per `select` and creates the device.
    ///
    /// `Auto` takes the first hardware adapter that meets D-003; `Index` requires the chosen
    /// adapter to meet it; `Warp` is accepted below the baseline (logged as a warning), because
    /// it exists for tests on machines without a GPU.
    pub fn create_device(&self, select: AdapterSelect) -> Result<Device> {
        let adapter = match select {
            AdapterSelect::Warp => {
                let adapter = self.warp_adapter()?;
                if adapter.caps.is_none() {
                    return Err(RhiError::BaselineNotMet {
                        adapters: vec![(adapter.info.name.clone(), adapter.unmet())],
                    });
                }
                adapter
            }
            AdapterSelect::Index(index) => {
                let adapters = self.adapters()?;
                let count = adapters.len() as u32;
                let adapter = adapters
                    .into_iter()
                    .nth(index as usize)
                    .ok_or(RhiError::AdapterIndex { index, count })?;
                let unmet = adapter.unmet();
                if !unmet.is_empty() {
                    return Err(RhiError::BaselineNotMet {
                        adapters: vec![(adapter.info.name.clone(), unmet)],
                    });
                }
                adapter
            }
            AdapterSelect::Auto => {
                let adapters = self.adapters()?;
                let hardware: Vec<Adapter> = adapters
                    .into_iter()
                    .filter(|a| a.info.kind == AdapterKind::Hardware)
                    .collect();
                if hardware.is_empty() {
                    return Err(RhiError::NoAdapter);
                }
                let rejected: Vec<(String, Vec<Unmet>)> = hardware
                    .iter()
                    .map(|a| (a.info.name.clone(), a.unmet()))
                    .collect();
                hardware
                    .into_iter()
                    .find(|a| a.unmet().is_empty())
                    .ok_or(RhiError::BaselineNotMet { adapters: rejected })?
            }
        };
        Device::new(self, adapter)
    }
}

fn describe(raw: &IDXGIAdapter4, index: u32) -> Result<(AdapterInfo, (u32, i32))> {
    // SAFETY: plain query on a valid adapter.
    let d = unsafe { raw.GetDesc3() }.map_err(api("IDXGIAdapter4::GetDesc3"))?;
    let kind = if d.Flags.0 & DXGI_ADAPTER_FLAG3_SOFTWARE.0 != 0 {
        AdapterKind::Software
    } else {
        AdapterKind::Hardware
    };
    // SAFETY: plain query; the IDXGIDevice IID returns the user-mode driver version.
    let driver = unsafe { raw.CheckInterfaceSupport(&IDXGIDevice::IID) }
        .ok()
        .map(|v| {
            #[allow(clippy::cast_sign_loss)]
            let v = v as u64;
            format!(
                "{}.{}.{}.{}",
                v >> 48,
                (v >> 32) & 0xFFFF,
                (v >> 16) & 0xFFFF,
                v & 0xFFFF
            )
        });
    let info = AdapterInfo {
        index,
        name: from_wide_buf(&d.Description),
        vendor: Vendor::from_pci_id(d.VendorId),
        vendor_id: d.VendorId,
        device_id: d.DeviceId,
        kind,
        dedicated_video_memory: d.DedicatedVideoMemory as u64,
        shared_system_memory: d.SharedSystemMemory as u64,
        driver_version: driver,
    };
    Ok((info, (d.AdapterLuid.LowPart, d.AdapterLuid.HighPart)))
}

fn probe(raw: IDXGIAdapter4, index: u32) -> Result<Adapter> {
    let (info, luid) = describe(&raw, index)?;
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: valid adapter; out-parameter device.
    let created = unsafe { D3D12CreateDevice(&raw, D3D_FEATURE_LEVEL_11_0, &mut device) };
    let device = created.ok().and(device);
    let caps = device.as_ref().map(query_capabilities);
    Ok(Adapter {
        info,
        caps,
        raw,
        luid,
        device,
    })
}

const fn list_type(kind: QueueKind) -> D3D12_COMMAND_LIST_TYPE {
    match kind {
        QueueKind::Graphics => D3D12_COMMAND_LIST_TYPE_DIRECT,
        QueueKind::Compute => D3D12_COMMAND_LIST_TYPE_COMPUTE,
        QueueKind::Copy => D3D12_COMMAND_LIST_TYPE_COPY,
    }
}

/// A command queue with a timeline fence: every [`Queue::signal`] returns the next value.
#[derive(Debug)]
pub struct Queue {
    kind: QueueKind,
    raw: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// Last value signaled; the lock also orders submissions against their signal values.
    signaled: Mutex<u64>,
}

impl Queue {
    fn new(device: &ID3D12Device, kind: QueueKind) -> Result<Queue> {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: list_type(kind),
            Priority: 0,
            Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
            NodeMask: 0,
        };
        // SAFETY: valid device and descriptor.
        let raw: ID3D12CommandQueue = unsafe { device.CreateCommandQueue(&desc) }
            .map_err(api("ID3D12Device::CreateCommandQueue"))?;
        // SAFETY: as above.
        let fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .map_err(api("ID3D12Device::CreateFence"))?;
        set_name(&raw, &format!("fe.{}", kind.as_str()));
        set_name(&fence, &format!("fe.{}.fence", kind.as_str()));
        Ok(Queue {
            kind,
            raw,
            fence,
            signaled: Mutex::new(0),
        })
    }

    pub fn kind(&self) -> QueueKind {
        self.kind
    }

    pub fn raw(&self) -> &ID3D12CommandQueue {
        &self.raw
    }

    /// Signals the next timeline value after all work submitted so far; returns it.
    pub fn signal(&self) -> Result<u64> {
        let mut signaled = self.signaled.lock().unwrap_or_else(|e| e.into_inner());
        let value = *signaled + 1;
        // SAFETY: valid queue and fence.
        unsafe { self.raw.Signal(&self.fence, value) }
            .map_err(api("ID3D12CommandQueue::Signal"))?;
        *signaled = value;
        Ok(value)
    }

    /// Executes a closed command list, then signals; returns the value that marks its end.
    fn execute(&self, list: &ID3D12GraphicsCommandList7) -> Result<u64> {
        let mut signaled = self.signaled.lock().unwrap_or_else(|e| e.into_inner());
        let value = *signaled + 1;
        let lists = [Some(list.cast::<ID3D12CommandList>().map_err(api("cast"))?)];
        // SAFETY: a closed list of this queue's type; the fence is valid. The lock keeps the
        // execute/signal pair ordered against other submissions.
        unsafe {
            self.raw.ExecuteCommandLists(&lists);
            self.raw.Signal(&self.fence, value)
        }
        .map_err(api("ID3D12CommandQueue::Signal"))?;
        *signaled = value;
        Ok(value)
    }

    /// Highest value the GPU has reached (`u64::MAX` once the device is removed).
    pub fn completed(&self) -> u64 {
        // SAFETY: valid fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    pub fn last_signaled(&self) -> u64 {
        *self.signaled.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// State shared by the device and every object that defers its destruction (buffers,
/// textures, descriptors, pipelines): the queues and the retirement queue.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) queues: [Queue; 3],
    retired: Mutex<VecDeque<Retired>>,
    /// Command lists being recorded per queue (not yet submitted or dropped).
    open: [AtomicU32; 3],
}

/// Counts a command list as open on its queue until submitted or dropped.
#[derive(Debug)]
pub(crate) struct OpenList {
    shared: Arc<Shared>,
    queue: usize,
}

impl OpenList {
    pub(crate) fn new(shared: &Arc<Shared>, kind: QueueKind) -> OpenList {
        let queue = queue_index(kind);
        shared.open[queue].fetch_add(1, Ordering::SeqCst);
        OpenList {
            shared: Arc::clone(shared),
            queue,
        }
    }
}

impl Drop for OpenList {
    fn drop(&mut self) {
        self.shared.open[self.queue].fetch_sub(1, Ordering::SeqCst);
    }
}

impl Shared {
    /// Keeps `object` alive until every queue has passed the work submitted so far, and the
    /// work of any command list still being recorded (which may reference the object): on a
    /// queue with open lists that is the next fence value or later.
    pub(crate) fn retire(&self, object: impl Send + 'static) {
        let fence = |i: usize| {
            let signaled = self.queues[i].last_signaled();
            if self.open[i].load(Ordering::SeqCst) > 0 {
                signaled + 1
            } else {
                signaled
            }
        };
        let fences = [fence(0), fence(1), fence(2)];
        self.retired
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Retired {
                fences,
                object: Box::new(object),
            });
    }

    /// Drops retired objects the GPU is done with; returns how many are still pending.
    pub(crate) fn collect(&self) -> usize {
        let completed = [
            self.queues[0].completed(),
            self.queues[1].completed(),
            self.queues[2].completed(),
        ];
        let ready: Vec<Retired> = {
            let mut retired = self.retired.lock().unwrap_or_else(|e| e.into_inner());
            let mut ready = Vec::new();
            while retired.front().is_some_and(|r| {
                r.fences
                    .iter()
                    .zip(completed)
                    .all(|(f, c)| c >= *f && c != u64::MAX)
            }) {
                ready.extend(retired.pop_front());
            }
            ready
        };
        // Dropped outside the lock: dropping may retire more objects (nested resources).
        drop(ready);
        let pending = self.retired.lock().unwrap_or_else(|e| e.into_inner()).len();
        fe_core::stat_set!("rhi.retired_pending", pending as i64);
        pending
    }

    /// Drops everything retired (the GPU must be idle).
    fn clear(&self) {
        let all: Vec<Retired> = self
            .retired
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        drop(all);
    }
}

/// A D3D12 device with graphics, compute and copy queues.
#[derive(Debug)]
pub struct Device {
    // Field order is drop order: pools, heaps and the root signature go first, the device last.
    pools: [Mutex<VecDeque<Pooled>>; 3],
    pub(crate) descriptors: Descriptors,
    pub(crate) root: ID3D12RootSignature,
    pub(crate) memory: Arc<Memory>,
    pub(crate) shared: Arc<Shared>,
    messages: Option<MessageSink>,
    counters: Arc<Counters>,
    info: AdapterInfo,
    caps: Capabilities,
    unmet: Vec<Unmet>,
    debug: DebugLevel,
    dred: bool,
    adapter: IDXGIAdapter4,
    factory: IDXGIFactory6,
    pub(crate) raw10: ID3D12Device10,
    pub(crate) raw: ID3D12Device,
}

/// An allocator + list pair waiting for its fence before reuse.
#[derive(Debug)]
struct Pooled {
    fence: u64,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
}

/// An object kept alive until the GPU has passed the fence values recorded at retirement.
struct Retired {
    /// Last signaled value of each queue (graphics, compute, copy) when retired.
    fences: [u64; 3],
    #[allow(dead_code, reason = "held only so that dropping it is deferred")]
    object: Box<dyn Send>,
}

impl std::fmt::Debug for Retired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Retired")
            .field("fences", &self.fences)
            .finish_non_exhaustive()
    }
}

const fn queue_index(kind: QueueKind) -> usize {
    match kind {
        QueueKind::Graphics => 0,
        QueueKind::Compute => 1,
        QueueKind::Copy => 2,
    }
}

impl Device {
    fn new(instance: &Instance, adapter: Adapter) -> Result<Device> {
        let Adapter {
            info,
            caps,
            raw: adapter_raw,
            device,
            ..
        } = adapter;
        let raw = match device {
            Some(d) => d,
            None => {
                let mut d: Option<ID3D12Device> = None;
                // SAFETY: valid adapter; out-parameter device.
                unsafe { D3D12CreateDevice(&adapter_raw, D3D_FEATURE_LEVEL_11_0, &mut d) }
                    .map_err(api("D3D12CreateDevice"))?;
                d.ok_or(RhiError::NoAdapter)?
            }
        };
        let caps = caps.unwrap_or_else(|| query_capabilities(&raw));
        let unmet = Baseline::D003.check(&caps);
        set_name(&raw, "fe.device");
        let raw10: ID3D12Device10 = raw.cast().map_err(|_| RhiError::Api {
            call: "cast ID3D12Device10",
            code: 0,
            message: "the D3D12 runtime is too old for Enhanced Barriers (ID3D12Device10); \
                      update Windows or the GPU driver"
                .to_owned(),
        })?;
        if !caps.enhanced_barriers {
            return Err(RhiError::BaselineNotMet {
                adapters: vec![(
                    info.name.clone(),
                    vec![Unmet {
                        requirement: "enhanced barriers",
                        required: "yes".to_owned(),
                        found: "no (update the GPU driver)".to_owned(),
                    }],
                )],
            });
        }
        let counters = Arc::new(Counters::default());
        let messages = if instance.debug == DebugLevel::Off {
            None
        } else {
            let sink = MessageSink::register(&raw, &counters);
            if sink.is_none() {
                tracing::warn!("validation messages will not reach the log");
            }
            sink
        };
        let queues = [
            Queue::new(&raw, QueueKind::Graphics)?,
            Queue::new(&raw, QueueKind::Compute)?,
            Queue::new(&raw, QueueKind::Copy)?,
        ];
        let shared = Arc::new(Shared {
            queues,
            retired: Mutex::new(VecDeque::new()),
            open: Default::default(),
        });
        let memory = Arc::new(Memory::new(&raw10)?);
        let descriptors = Descriptors::new(&raw)?;
        let root = universal_root_signature(&raw)?;
        if !unmet.is_empty() {
            let list: Vec<String> = unmet.iter().map(ToString::to_string).collect();
            tracing::warn!(
                adapter = %info.name,
                unmet = %list.join("; "),
                "GPU is below the D-003 baseline (allowed for WARP test devices only)"
            );
        }
        Ok(Device {
            pools: Default::default(),
            descriptors,
            root,
            memory,
            shared,
            messages,
            counters,
            info,
            caps,
            unmet,
            debug: instance.debug,
            dred: instance.dred,
            adapter: adapter_raw,
            factory: instance.factory.clone(),
            raw10,
            raw,
        })
    }

    pub fn info(&self) -> &AdapterInfo {
        &self.info
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.caps
    }

    /// D-003 requirements this device does not meet (non-empty only for WARP).
    pub fn unmet_baseline(&self) -> &[Unmet] {
        &self.unmet
    }

    pub fn debug_level(&self) -> DebugLevel {
        self.debug
    }

    /// Whether validation messages are routed to the log and counted.
    pub fn validation_routed(&self) -> bool {
        self.messages.is_some()
    }

    /// Validation messages so far (zero without validation).
    pub fn validation(&self) -> ValidationCounts {
        self.counters.snapshot()
    }

    pub fn queue(&self, kind: QueueKind) -> &Queue {
        &self.shared.queues[queue_index(kind)]
    }

    /// A command list ready for recording on `kind`'s queue. Allocators are pooled and reused
    /// once the GPU has finished the work recorded with them.
    pub fn command_list(&self, kind: QueueKind) -> Result<CommandList> {
        let completed = self.queue(kind).completed();
        if completed == u64::MAX {
            return Err(self.removed_error());
        }
        let reusable = {
            let mut pool = self.pools[queue_index(kind)]
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match pool.front() {
                Some(p) if p.fence <= completed => pool.pop_front(),
                _ => None,
            }
        };
        let (allocator, list) = match reusable {
            Some(p) => {
                // SAFETY: the GPU finished this allocator's work (fence checked above).
                unsafe { p.allocator.Reset() }.map_err(api("ID3D12CommandAllocator::Reset"))?;
                (p.allocator, p.list)
            }
            None => {
                let ty = list_type(kind);
                // SAFETY: valid device and list type.
                let allocator: ID3D12CommandAllocator =
                    unsafe { self.raw.CreateCommandAllocator(ty) }
                        .map_err(api("ID3D12Device::CreateCommandAllocator"))?;
                let device4: ID3D12Device4 = self.raw.cast().map_err(api("cast ID3D12Device4"))?;
                // SAFETY: as above; the list is created closed.
                let list: ID3D12GraphicsCommandList7 =
                    unsafe { device4.CreateCommandList1(0, ty, D3D12_COMMAND_LIST_FLAG_NONE) }
                        .map_err(api("ID3D12Device4::CreateCommandList1"))?;
                set_name(&list, &format!("fe.{}.list", kind.as_str()));
                fe_core::stat_add!("rhi.command_allocators_created", 1);
                (allocator, list)
            }
        };
        // SAFETY: the list is closed and the allocator is reset (or new).
        unsafe { list.Reset(&allocator, None) }.map_err(api("ID3D12GraphicsCommandList::Reset"))?;
        if kind != QueueKind::Copy {
            let heaps = [
                Some(self.descriptors.resources.heap().clone()),
                Some(self.descriptors.samplers.heap().clone()),
            ];
            // SAFETY: recording list; shader-visible heaps and the universal root signature.
            // Heaps are set before the root signature, as direct heap indexing requires.
            unsafe {
                list.SetDescriptorHeaps(&heaps);
                list.SetComputeRootSignature(&self.root);
                if kind == QueueKind::Graphics {
                    list.SetGraphicsRootSignature(&self.root);
                }
            }
        }
        Ok(CommandList::new(
            kind,
            allocator,
            list,
            OpenList::new(&self.shared, kind),
        ))
    }

    /// Allocator/list pairs pooled for `kind` (diagnostics and tests).
    pub fn pooled_command_lists(&self, kind: QueueKind) -> usize {
        self.pools[queue_index(kind)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Closes and executes `list`; returns the fence value on its queue that marks its end.
    pub fn submit(&self, list: CommandList) -> Result<u64> {
        let (kind, allocator, list, open) = list.into_parts();
        // SAFETY: a recording list.
        let closed = unsafe { list.Close() };
        self.removal_aware(closed.map_err(api("ID3D12GraphicsCommandList::Close")))?;
        let value = self.removal_aware(self.queue(kind).execute(&list))?;
        // Closed only after the signal value exists: objects retired meanwhile wait for it.
        drop(open);
        self.pools[queue_index(kind)]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(Pooled {
                fence: value,
                allocator,
                list,
            });
        self.collect_retired();
        Ok(value)
    }

    /// A buffer in `memory`. GPU-local buffers can be written by shaders (UAV). Dropping it
    /// defers the release until the GPU is done with it.
    pub fn create_buffer(&self, size: u64, memory: MemoryKind, name: &str) -> Result<Buffer> {
        self.removal_aware(Buffer::create(
            &self.shared,
            &self.memory,
            size,
            BufferKind::Memory(memory),
            name,
        ))
    }

    /// A 2D texture usable as a copy source and destination, starting in `Present`/common
    /// layout.
    pub fn create_texture_2d(
        &self,
        width: u32,
        height: u32,
        format: Format,
        name: &str,
    ) -> Result<Texture> {
        self.create_texture(width, height, format, TextureUsage::default(), name)
    }

    /// A 2D texture with `usage` (render target / storage textures start `Undefined`; see
    /// [`Texture::initial_layout`]).
    pub fn create_texture(
        &self,
        width: u32,
        height: u32,
        format: Format,
        usage: TextureUsage,
        name: &str,
    ) -> Result<Texture> {
        self.create_texture_mips(width, height, 1, format, usage, name)
    }

    /// A 2D texture with `mip_levels` mips (sampled material textures: one per cooked mip).
    pub fn create_texture_mips(
        &self,
        width: u32,
        height: u32,
        mip_levels: u32,
        format: Format,
        usage: TextureUsage,
        name: &str,
    ) -> Result<Texture> {
        self.removal_aware(Texture::create_2d(
            &self.shared,
            &self.memory,
            (width, height, mip_levels),
            format,
            usage,
            name,
        ))
    }

    /// GPU memory in use by buffers and textures.
    pub fn memory_report(&self) -> MemoryReport {
        self.memory.report()
    }

    /// How `texture`'s pixels (mip 0) are laid out in a buffer for copies.
    pub fn footprint(&self, texture: &Texture) -> Footprint {
        footprint(&self.raw10, texture)
    }

    /// How mip `mip` of `texture` is laid out in a buffer for copies (offset 0; place it with
    /// [`Footprint::at`]).
    pub fn footprint_mip(&self, texture: &Texture, mip: u32) -> Footprint {
        crate::resource::footprint_mip(&self.raw10, texture, mip)
    }

    /// A flip-model swapchain for the Win32 window `hwnd`, presenting on the graphics queue.
    pub fn create_swapchain(&self, hwnd: isize, desc: SwapchainDesc) -> Result<Swapchain> {
        self.removal_aware(Swapchain::create(self, hwnd, desc))
    }

    /// A swapchain for composition (DirectComposition visual content; editor viewports).
    pub fn create_composition_swapchain(&self, desc: SwapchainDesc) -> Result<Swapchain> {
        self.removal_aware(Swapchain::create_for_composition(self, desc))
    }

    /// Keeps `object` alive until the GPU has finished all work submitted so far (deferred
    /// destruction). Buffers, textures, descriptors and pipelines do this themselves on drop.
    pub fn retire(&self, object: impl Send + 'static) {
        self.shared.retire(object);
    }

    /// Frees retired objects the GPU is done with; returns how many are still pending. Runs on
    /// every submit; call it explicitly to release memory sooner.
    pub fn collect_retired(&self) -> usize {
        let pending = self.shared.collect();
        let report = self.memory.report();
        fe_core::stat_set!("rhi.gpu_memory_allocated", report.allocated as i64);
        fe_core::stat_set!("rhi.gpu_memory_reserved", report.reserved as i64);
        pending
    }

    pub fn raw(&self) -> &ID3D12Device {
        &self.raw
    }

    pub fn factory(&self) -> &IDXGIFactory6 {
        &self.factory
    }

    pub fn adapter(&self) -> &IDXGIAdapter4 {
        &self.adapter
    }

    /// Why the device was lost, with DRED breadcrumbs; `None` while it is healthy.
    pub fn removed_report(&self) -> Option<RemovedReport> {
        removed_report(&self.raw)
    }

    fn removed_error(&self) -> RhiError {
        RhiError::DeviceRemoved(Box::new(self.removed_report().unwrap_or_else(|| {
            RemovedReport {
                reason: "unknown (fence reported device loss)".to_owned(),
                ..RemovedReport::default()
            }
        })))
    }

    /// `Err(DeviceRemoved)` if the device was lost.
    pub fn check(&self) -> Result<()> {
        match self.removed_report() {
            Some(report) => Err(RhiError::DeviceRemoved(Box::new(report))),
            None => Ok(()),
        }
    }

    /// [`Device::wait`] polling the fence instead of blocking: the thread stays busy, so the
    /// OS keeps its core's clock up and keeps it where it is (measurements of CPU time per
    /// frame would otherwise grow with the time spent waiting, on a hybrid CPU especially).
    pub fn wait_spinning(&self, kind: QueueKind, value: u64, timeout_ms: u32) -> Result<()> {
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(u64::from(timeout_ms));
        loop {
            let done = self.queue(kind).completed();
            if done == u64::MAX {
                return Err(self.removed_error());
            }
            if done >= value {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                return Err(RhiError::Timeout {
                    what: format!("{} queue reaching fence value {value}", kind.as_str()),
                    millis: timeout_ms,
                });
            }
            std::hint::spin_loop();
        }
    }

    /// Blocks until `kind`'s queue reaches `value`, at most `timeout_ms`.
    pub fn wait(&self, kind: QueueKind, value: u64, timeout_ms: u32) -> Result<()> {
        let queue = self.queue(kind);
        let done = queue.completed();
        if done == u64::MAX {
            return Err(self.removed_error());
        }
        if done >= value {
            return Ok(());
        }
        // SAFETY: plain auto-reset event creation.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }
            .map_err(api("CreateEventW"))?;
        // SAFETY: valid fence and event; the event outlives the wait below.
        let armed = unsafe { queue.fence.SetEventOnCompletion(value, event) }
            .map_err(api("ID3D12Fence::SetEventOnCompletion"));
        let outcome = armed.map(|()| {
            // SAFETY: valid event handle.
            unsafe { WaitForSingleObject(event, timeout_ms) }
        });
        // SAFETY: the handle came from CreateEventW and is closed once.
        let _ = unsafe { CloseHandle(event) };
        let outcome = outcome?;
        if queue.completed() == u64::MAX || self.removed_report().is_some() {
            return Err(self.removed_error());
        }
        if outcome == WAIT_TIMEOUT {
            return Err(RhiError::Timeout {
                what: format!("{} queue reaching fence value {value}", kind.as_str()),
                millis: timeout_ms,
            });
        }
        debug_assert_eq!(outcome, WAIT_OBJECT_0);
        Ok(())
    }

    /// Waits until every queue has finished all submitted work.
    pub fn wait_idle(&self, timeout_ms: u32) -> Result<()> {
        for queue in &self.shared.queues {
            let value = self.removal_aware(queue.signal())?;
            self.wait(queue.kind, value, timeout_ms)?;
        }
        Ok(())
    }

    /// API failures caused by device loss become [`RhiError::DeviceRemoved`] with the report.
    pub fn removal_aware<T>(&self, result: Result<T>) -> Result<T> {
        match result {
            Err(RhiError::Api { .. }) if self.removed_report().is_some() => {
                Err(self.removed_error())
            }
            other => other,
        }
    }

    /// Removes the device on purpose (`ID3D12Device5::RemoveDevice`), to test removal
    /// handling. The device is unusable afterwards.
    pub fn simulate_removal(&self) -> Result<()> {
        let d5: ID3D12Device5 = self.raw.cast().map_err(api("cast ID3D12Device5"))?;
        // SAFETY: valid device; removal is the point.
        unsafe { d5.RemoveDevice() };
        Ok(())
    }

    /// JSON report: adapter, capabilities, baseline verdict, validation state.
    pub fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "backend": crate::BACKEND,
            "adapter": self.info,
            "capabilities": self.caps,
            "meets_baseline": self.unmet.is_empty(),
            "unmet": self.unmet,
            "debug": self.debug,
            "validation_routed": self.validation_routed(),
            "dred": self.dred,
            "validation": self.validation(),
        })
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // Nothing may be freed while the GPU still uses it: wait, then release retired objects.
        if let Err(e) = self.wait_idle(10_000) {
            tracing::warn!("GPU did not go idle before device shutdown: {e}");
        }
        self.shared.clear();
    }
}
