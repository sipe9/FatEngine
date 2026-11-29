//! A ring allocator over one persistently mapped upload buffer (rhi.md: upload rings).
//!
//! Each frame (or batch) allocates CPU-written, GPU-read memory from the ring, then tells the
//! ring which queue fence ends the GPU work that reads it ([`UploadRing::submitted`]). Space is
//! reclaimed when that fence completes; an allocation that does not fit waits for the oldest
//! batch. Allocations never wrap around the end of the buffer (the tail is skipped instead).

use std::collections::VecDeque;

use fe_rhi::{MemoryKind, QueueKind, Result, RhiError};

use crate::device::Device;
use crate::resource::Buffer;

/// How long an allocation waits for the GPU to free ring space.
const WAIT_TIMEOUT_MS: u32 = 10_000;

/// A ring of upload memory.
#[derive(Debug)]
pub struct UploadRing {
    buffer: Buffer,
    capacity: u64,
    /// Virtual (ever-increasing) offsets: the physical offset is `virtual % capacity`.
    head: u64,
    tail: u64,
    /// Allocations not yet covered by a fence (from `tail` of the open batch to `head`).
    batch_start: u64,
    /// Batches in flight: (virtual end, queue, fence value).
    in_flight: VecDeque<(u64, QueueKind, u64)>,
}

/// One allocation: write `bytes`, then let the GPU read from `buffer` at `offset` /
/// `gpu_address`.
#[derive(Debug)]
pub struct UploadSlice<'a> {
    pub bytes: &'a mut [u8],
    pub offset: u64,
    pub gpu_address: u64,
}

impl UploadRing {
    pub fn new(device: &Device, capacity: u64, name: &str) -> Result<UploadRing> {
        let buffer = device.create_buffer(capacity, MemoryKind::Upload, name)?;
        Ok(UploadRing {
            capacity: buffer.size(),
            buffer,
            head: 0,
            tail: 0,
            batch_start: 0,
            in_flight: VecDeque::new(),
        })
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }

    pub fn capacity(&self) -> u64 {
        self.capacity
    }

    /// Bytes allocated and not yet reclaimed.
    pub fn in_use(&self) -> u64 {
        self.head - self.tail
    }

    fn reclaim(&mut self, device: &Device) {
        while let Some(&(end, kind, fence)) = self.in_flight.front() {
            if device.queue(kind).completed() < fence {
                break;
            }
            self.tail = end;
            self.in_flight.pop_front();
        }
    }

    /// Allocates `size` bytes aligned to `align` (a power of two, e.g. 256 for constant
    /// buffers). Waits for the GPU if the ring is full.
    pub fn alloc(&mut self, device: &Device, size: u64, align: u64) -> Result<UploadSlice<'_>> {
        debug_assert!(align.is_power_of_two());
        if size > self.capacity {
            return Err(RhiError::Api {
                call: "UploadRing::alloc",
                code: 0,
                message: format!("{size} bytes exceed the ring capacity of {}", self.capacity),
            });
        }
        self.reclaim(device);
        loop {
            let physical = self.head % self.capacity;
            let aligned = physical.next_multiple_of(align);
            // Never straddle the end: skip to the start of the next lap instead.
            let skip = if aligned + size > self.capacity {
                self.capacity - physical
            } else {
                aligned - physical
            };
            let needed = skip + size;
            if self.head + needed - self.tail <= self.capacity {
                self.head += skip;
                let offset = self.head % self.capacity;
                self.head += size;
                let gpu_address = self.buffer.gpu_address() + offset;
                let bytes =
                    &mut self.buffer.upload_mut()[offset as usize..(offset + size) as usize];
                return Ok(UploadSlice {
                    bytes,
                    offset,
                    gpu_address,
                });
            }
            // Full: wait for the oldest batch (or fail if the open batch alone fills the ring).
            let Some(&(_, kind, fence)) = self.in_flight.front() else {
                return Err(RhiError::Api {
                    call: "UploadRing::alloc",
                    code: 0,
                    message: "the open batch fills the ring; call `submitted` between batches"
                        .to_owned(),
                });
            };
            device.wait(kind, fence, WAIT_TIMEOUT_MS)?;
            self.reclaim(device);
        }
    }

    /// Marks everything allocated since the last call as read by GPU work that ends with
    /// `fence` on `kind`'s queue.
    pub fn submitted(&mut self, kind: QueueKind, fence: u64) {
        if self.head > self.batch_start {
            self.in_flight.push_back((self.head, kind, fence));
            self.batch_start = self.head;
        }
    }
}
