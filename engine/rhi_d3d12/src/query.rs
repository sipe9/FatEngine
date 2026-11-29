//! GPU timestamp queries (per-pass GPU timings, the M2.4 perf baseline).

use fe_rhi::{MemoryKind, QueueKind, Result, RhiError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP, ID3D12QueryHeap,
};

use crate::device::Device;
use crate::resource::Buffer;
use crate::util::{api, set_name};

/// A heap of timestamp queries with a readback buffer to resolve them into.
#[derive(Debug)]
pub struct TimestampPool {
    pub(crate) heap: ID3D12QueryHeap,
    pub(crate) readback: Buffer,
    count: u32,
}

impl TimestampPool {
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Resolved timestamps `first..first + count` (ticks; see
    /// [`Device::timestamp_frequency`]). Read only after the work that resolved them finished.
    pub fn read(&self, first: u32, count: u32) -> Vec<u64> {
        let bytes = self.readback.readback();
        (first..first + count)
            .map(|i| {
                let at = i as usize * 8;
                u64::from_le_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
            })
            .collect()
    }
}

impl Device {
    /// A pool of `count` timestamp queries (graphics and compute queues).
    pub fn create_timestamp_pool(&self, count: u32, name: &str) -> Result<TimestampPool> {
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: count.max(1),
            NodeMask: 0,
        };
        let mut heap: Option<ID3D12QueryHeap> = None;
        // SAFETY: valid descriptor; out-parameter heap.
        unsafe { self.raw.CreateQueryHeap(&desc, &mut heap) }
            .map_err(api("ID3D12Device::CreateQueryHeap"))?;
        let heap = heap.ok_or_else(|| RhiError::Api {
            call: "ID3D12Device::CreateQueryHeap",
            code: 0,
            message: "no heap".to_owned(),
        })?;
        set_name(&heap, name);
        let readback = self.create_buffer(
            u64::from(count.max(1)) * 8,
            MemoryKind::Readback,
            &format!("{name}.readback"),
        )?;
        Ok(TimestampPool {
            heap,
            readback,
            count: count.max(1),
        })
    }

    /// Timestamp ticks per second on `kind`'s queue.
    pub fn timestamp_frequency(&self, kind: QueueKind) -> Result<u64> {
        // SAFETY: plain query on a valid queue.
        unsafe { self.queue(kind).raw().GetTimestampFrequency() }
            .map_err(api("ID3D12CommandQueue::GetTimestampFrequency"))
    }
}
