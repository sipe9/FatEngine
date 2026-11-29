//! Validation (debug layer, GPU-based validation), validation message routing, and
//! device-removed reports (DRED).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fe_rhi::{Breadcrumbs, DebugLevel, PageFault, RemovedReport, ValidationCounts};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_AUTO_BREADCRUMB_NODE1, D3D12_DRED_ALLOCATION_NODE1, D3D12_DRED_ENABLEMENT_FORCED_ON,
    D3D12_MESSAGE_CALLBACK_FLAG_NONE, D3D12_MESSAGE_CATEGORY, D3D12_MESSAGE_ID,
    D3D12_MESSAGE_SEVERITY, D3D12_MESSAGE_SEVERITY_CORRUPTION, D3D12_MESSAGE_SEVERITY_ERROR,
    D3D12_MESSAGE_SEVERITY_WARNING, D3D12GetDebugInterface, ID3D12Debug, ID3D12Debug1,
    ID3D12Device, ID3D12DeviceRemovedExtendedData1, ID3D12DeviceRemovedExtendedDataSettings,
    ID3D12DeviceRemovedExtendedDataSettings1, ID3D12InfoQueue1,
};
use windows::core::{Interface, PCSTR};

use crate::util::debug_name;

/// Turns on what `requested` asks for, as far as this machine allows; returns what is active.
/// Must run before any device is created.
pub(crate) fn enable_validation(requested: DebugLevel) -> DebugLevel {
    if requested == DebugLevel::Off {
        return DebugLevel::Off;
    }
    let mut debug: Option<ID3D12Debug> = None;
    // SAFETY: plain out-parameter call.
    if let Err(e) = unsafe { D3D12GetDebugInterface(&mut debug) } {
        tracing::warn!(
            error = %e.message().trim(),
            "D3D12 debug layer unavailable (install Windows 'Graphics Tools' optional feature); \
             validation is off"
        );
        return DebugLevel::Off;
    }
    let Some(debug) = debug else {
        return DebugLevel::Off;
    };
    // SAFETY: valid interface; no device exists yet (the instance guarantees the ordering).
    unsafe { debug.EnableDebugLayer() };
    if requested == DebugLevel::GpuValidation {
        match debug.cast::<ID3D12Debug1>() {
            // SAFETY: valid interface, before device creation.
            Ok(d1) => unsafe { d1.SetEnableGPUBasedValidation(true) },
            Err(_) => {
                tracing::warn!("GPU-based validation unavailable; using the debug layer only");
                return DebugLevel::Layer;
            }
        }
    }
    requested
}

/// Turns on DRED auto-breadcrumbs, breadcrumb contexts and page fault reports.
pub(crate) fn enable_dred() -> bool {
    let mut settings: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
    // SAFETY: plain out-parameter call.
    if unsafe { D3D12GetDebugInterface(&mut settings) }.is_err() {
        tracing::warn!("DRED unavailable; device-removed reports will have no breadcrumbs");
        return false;
    }
    let Some(settings) = settings else {
        return false;
    };
    // SAFETY: valid interface, before device creation.
    unsafe {
        settings.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
        settings.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
    }
    if let Ok(s1) = settings.cast::<ID3D12DeviceRemovedExtendedDataSettings1>() {
        // SAFETY: as above.
        unsafe { s1.SetBreadcrumbContextEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON) };
    }
    true
}

#[derive(Debug, Default)]
pub(crate) struct Counters {
    corruption: AtomicU64,
    errors: AtomicU64,
    warnings: AtomicU64,
}

impl Counters {
    pub(crate) fn snapshot(&self) -> ValidationCounts {
        ValidationCounts {
            corruption: self.corruption.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            warnings: self.warnings.load(Ordering::Relaxed),
        }
    }
}

/// Validation message callback, registered on a device's info queue.
#[derive(Debug)]
pub(crate) struct MessageSink {
    queue: ID3D12InfoQueue1,
    cookie: u32,
    /// Leaked `Arc` handed to the callback as its context; reclaimed in `Drop`.
    context: *const Counters,
}

// SAFETY: the raw pointer is an `Arc<Counters>` (atomics only); the info queue is thread-safe.
unsafe impl Send for MessageSink {}
// SAFETY: as above.
unsafe impl Sync for MessageSink {}

unsafe extern "system" fn on_message(
    _category: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    description: PCSTR,
    context: *mut core::ffi::c_void,
) {
    // SAFETY: `context` is the `Counters` pointer registered with this callback; it lives
    // until the callback is unregistered.
    let counters = unsafe { &*context.cast::<Counters>() };
    // SAFETY: the runtime passes a NUL-terminated message string valid for the call.
    let text = unsafe { description.to_string() }.unwrap_or_else(|_| "<invalid UTF-8>".into());
    let id = id.0;
    match severity {
        D3D12_MESSAGE_SEVERITY_CORRUPTION => {
            counters.corruption.fetch_add(1, Ordering::Relaxed);
            fe_core::stat_add!("rhi.validation.errors", 1);
            tracing::error!(target: "fe_rhi::validation", id, "D3D12 CORRUPTION: {text}");
        }
        D3D12_MESSAGE_SEVERITY_ERROR => {
            counters.errors.fetch_add(1, Ordering::Relaxed);
            fe_core::stat_add!("rhi.validation.errors", 1);
            tracing::error!(target: "fe_rhi::validation", id, "D3D12 ERROR: {text}");
        }
        D3D12_MESSAGE_SEVERITY_WARNING => {
            counters.warnings.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(target: "fe_rhi::validation", id, "D3D12 WARNING: {text}");
        }
        _ => tracing::trace!(target: "fe_rhi::validation", id, "D3D12: {text}"),
    }
}

impl MessageSink {
    /// Routes `device`'s validation messages to the log and `counters`. `None` when the device
    /// has no info queue (validation off) or the runtime is too old for callbacks.
    pub(crate) fn register(device: &ID3D12Device, counters: &Arc<Counters>) -> Option<MessageSink> {
        let queue = device.cast::<ID3D12InfoQueue1>().ok()?;
        let context = Arc::into_raw(Arc::clone(counters));
        let mut cookie = 0u32;
        // SAFETY: `on_message` matches `D3D12MessageFunc`; `context` stays valid until the
        // callback is unregistered in `Drop`.
        let result = unsafe {
            queue.RegisterMessageCallback(
                Some(on_message),
                D3D12_MESSAGE_CALLBACK_FLAG_NONE,
                context.cast_mut().cast(),
                &mut cookie,
            )
        };
        if let Err(e) = result {
            // SAFETY: the pointer came from `Arc::into_raw` above and was never shared.
            drop(unsafe { Arc::from_raw(context) });
            tracing::warn!(error = %e.message().trim(), "cannot register the D3D12 message callback");
            return None;
        }
        Some(MessageSink {
            queue,
            cookie,
            context,
        })
    }
}

impl Drop for MessageSink {
    fn drop(&mut self) {
        // SAFETY: the cookie came from `RegisterMessageCallback` on this queue.
        let _ = unsafe { self.queue.UnregisterMessageCallback(self.cookie) };
        // SAFETY: the callback can no longer run; the pointer came from `Arc::into_raw`.
        drop(unsafe { Arc::from_raw(self.context) });
    }
}

/// Removal reason names for the codes D3D12 reports.
fn reason_name(code: i32) -> &'static str {
    #[allow(clippy::cast_possible_wrap)] // HRESULTs are i32 bit patterns
    match code as u32 {
        0x887A_0005 => "DXGI_ERROR_DEVICE_REMOVED",
        0x887A_0006 => "DXGI_ERROR_DEVICE_HUNG",
        0x887A_0007 => "DXGI_ERROR_DEVICE_RESET",
        0x887A_0020 => "DXGI_ERROR_DRIVER_INTERNAL_ERROR",
        0x887A_0001 => "DXGI_ERROR_INVALID_CALL",
        0x8007_000E => "E_OUTOFMEMORY",
        _ => "unknown",
    }
}

const BREADCRUMB_OPS: [&str; 49] = [
    "SETMARKER",
    "BEGINEVENT",
    "ENDEVENT",
    "DRAWINSTANCED",
    "DRAWINDEXEDINSTANCED",
    "EXECUTEINDIRECT",
    "DISPATCH",
    "COPYBUFFERREGION",
    "COPYTEXTUREREGION",
    "COPYRESOURCE",
    "COPYTILES",
    "RESOLVESUBRESOURCE",
    "CLEARRENDERTARGETVIEW",
    "CLEARUNORDEREDACCESSVIEW",
    "CLEARDEPTHSTENCILVIEW",
    "RESOURCEBARRIER",
    "EXECUTEBUNDLE",
    "PRESENT",
    "RESOLVEQUERYDATA",
    "BEGINSUBMISSION",
    "ENDSUBMISSION",
    "DECODEFRAME",
    "PROCESSFRAMES",
    "ATOMICCOPYBUFFERUINT",
    "ATOMICCOPYBUFFERUINT64",
    "RESOLVESUBRESOURCEREGION",
    "WRITEBUFFERIMMEDIATE",
    "DECODEFRAME1",
    "SETPROTECTEDRESOURCESESSION",
    "DECODEFRAME2",
    "PROCESSFRAMES1",
    "BUILDRAYTRACINGACCELERATIONSTRUCTURE",
    "EMITRAYTRACINGACCELERATIONSTRUCTUREPOSTBUILDINFO",
    "COPYRAYTRACINGACCELERATIONSTRUCTURE",
    "DISPATCHRAYS",
    "INITIALIZEMETACOMMAND",
    "EXECUTEMETACOMMAND",
    "ESTIMATEMOTION",
    "RESOLVEMOTIONVECTORHEAP",
    "SETPIPELINESTATE1",
    "INITIALIZEEXTENSIONCOMMAND",
    "EXECUTEEXTENSIONCOMMAND",
    "DISPATCHMESH",
    "ENCODEFRAME",
    "RESOLVEENCODEROUTPUTMETADATA",
    "BARRIER",
    "BEGIN_COMMAND_LIST",
    "DISPATCHGRAPH",
    "SETPROGRAM",
];

fn op_name(op: i32) -> String {
    usize::try_from(op)
        .ok()
        .and_then(|i| BREADCRUMB_OPS.get(i))
        .map_or_else(|| format!("OP({op})"), |s| (*s).to_owned())
}

/// Ops shown around the failure point.
const OPS_CONTEXT: u32 = 4;

/// # Safety
/// `node` must be null or the head of a DRED breadcrumb list owned by a live device.
unsafe fn breadcrumbs(mut node: *const D3D12_AUTO_BREADCRUMB_NODE1) -> Vec<Breadcrumbs> {
    let mut lists = Vec::new();
    // SAFETY: `node` is null or a valid list node (caller contract; DRED keeps nodes alive).
    while let Some(n) = unsafe { node.as_ref() } {
        node = n.pNext;
        let total = n.BreadcrumbCount;
        let completed = if n.pLastBreadcrumbValue.is_null() {
            0
        } else {
            // SAFETY: non-null; DRED points it at the node's live breadcrumb counter.
            unsafe { *n.pLastBreadcrumbValue }
        };
        if completed >= total {
            continue; // this list finished; not where the GPU stopped
        }
        let first = completed.saturating_sub(OPS_CONTEXT);
        let last = total.min(completed + OPS_CONTEXT);
        let ops = (first..last)
            .map(|i| {
                let op = if n.pCommandHistory.is_null() {
                    -1
                } else {
                    // SAFETY: the history holds `BreadcrumbCount` entries and `i < total`.
                    unsafe { (*n.pCommandHistory.add(i as usize)).0 }
                };
                let mark = if i == completed { "*" } else { "" };
                format!("{mark}{}", op_name(op))
            })
            .collect();
        // SAFETY: DRED name pointers are null or NUL-terminated strings owned by the node.
        let queue = unsafe { debug_name(n.pCommandQueueDebugNameW, n.pCommandQueueDebugNameA) };
        // SAFETY: as above.
        let list = unsafe { debug_name(n.pCommandListDebugNameW, n.pCommandListDebugNameA) };
        lists.push(Breadcrumbs {
            queue,
            command_list: list,
            completed,
            total,
            ops,
        });
    }
    lists
}

/// # Safety
/// `node` must be null or the head of a DRED allocation list owned by a live device.
unsafe fn allocations(mut node: *const D3D12_DRED_ALLOCATION_NODE1) -> Vec<String> {
    let mut names = Vec::new();
    // SAFETY: `node` is null or a valid list node (caller contract).
    while let Some(n) = unsafe { node.as_ref() } {
        node = n.pNext;
        // SAFETY: DRED name pointers are null or NUL-terminated strings owned by the node.
        let name = unsafe { debug_name(n.ObjectNameW, n.ObjectNameA) };
        names.push(format!("{name} (type {})", n.AllocationType.0));
    }
    names
}

/// The removal report for `device`, or `None` if it is not removed.
pub(crate) fn removed_report(device: &ID3D12Device) -> Option<RemovedReport> {
    // SAFETY: plain query on a valid device.
    let reason = unsafe { device.GetDeviceRemovedReason() }.err()?;
    let code = reason.code().0;
    let mut report = RemovedReport {
        #[allow(clippy::cast_sign_loss)]
        reason: format!("{:#010X} {}", code as u32, reason_name(code)),
        ..RemovedReport::default()
    };
    if let Ok(dred) = device.cast::<ID3D12DeviceRemovedExtendedData1>() {
        // SAFETY: valid interface on a removed device (the state DRED exists for). The lists
        // are read while `device` is alive.
        unsafe {
            if let Ok(out) = dred.GetAutoBreadcrumbsOutput1() {
                report.breadcrumbs = breadcrumbs(out.pHeadAutoBreadcrumbNode);
            }
            if let Ok(pf) = dred.GetPageFaultAllocationOutput1()
                && pf.PageFaultVA != 0
            {
                report.page_fault = Some(PageFault {
                    virtual_address: pf.PageFaultVA,
                    existing: allocations(pf.pHeadExistingAllocationNode),
                    recently_freed: allocations(pf.pHeadRecentFreedAllocationNode),
                });
            }
        }
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_names() {
        assert_eq!(op_name(6), "DISPATCH");
        assert_eq!(op_name(42), "DISPATCHMESH");
        assert_eq!(op_name(48), "SETPROGRAM");
        assert_eq!(op_name(99), "OP(99)");
        assert_eq!(op_name(-1), "OP(-1)");
    }

    #[test]
    fn reason_names() {
        #[allow(clippy::cast_possible_wrap)]
        let hung = 0x887A_0006u32 as i32;
        assert_eq!(reason_name(hung), "DXGI_ERROR_DEVICE_HUNG");
        assert_eq!(reason_name(0), "unknown");
    }
}
