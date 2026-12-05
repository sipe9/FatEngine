//! Where the process's threads run: measurements (`fe perf`) keep them on the performance cores.
//!
//! On a hybrid CPU the OS places a thread on a performance or an efficiency core as it judges
//! its load. A run stays where it was put, so CPU timings of the same build came out in two
//! modes about 1.4 times apart (the M2.7 gate maps on a Core Ultra 7 270K, 2026-12-05).

/// Restricts the process's threads to its fastest cores: the CPU sets of the highest
/// efficiency class (performance cores on a hybrid CPU). Returns their logical processor
/// indices, or `None` when every core is of one class (nothing to choose) or the platform has
/// no CPU sets.
pub fn use_performance_cores() -> Result<Option<Vec<u8>>, String> {
    #[cfg(windows)]
    {
        windows_impl::use_performance_cores()
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

#[cfg(windows)]
mod windows_impl {
    use windows::Win32::System::SystemInformation::{
        CpuSetInformation, GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessDefaultCpuSets};

    /// One CPU set: its id, logical processor and efficiency class.
    pub(super) struct CpuSet {
        id: u32,
        logical: u8,
        class: u8,
    }

    pub(super) fn cpu_sets() -> Result<Vec<CpuSet>, String> {
        let mut len = 0u32;
        // SAFETY: a size query (no buffer); `len` outlives the call.
        let _ = unsafe { GetSystemCpuSetInformation(None, 0, &mut len, None, None) };
        if len == 0 {
            return Err("GetSystemCpuSetInformation returned no size".to_owned());
        }
        // u64s keep the entries 8-byte aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        let first = buf.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>();
        // SAFETY: the buffer holds `len` bytes, as the size query asked for.
        unsafe { GetSystemCpuSetInformation(Some(first), len, &mut len, None, None) }
            .ok()
            .map_err(|e| format!("GetSystemCpuSetInformation: {e}"))?;
        let mut sets = Vec::new();
        let mut offset = 0usize;
        let base = buf.as_ptr().cast::<u8>();
        while offset + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= len as usize {
            // SAFETY: `offset` is the start of an entry the call wrote, within `len` bytes;
            // entries are laid out at their `Size` strides, which keep the struct's alignment.
            let entry = unsafe { &*base.add(offset).cast::<SYSTEM_CPU_SET_INFORMATION>() };
            if entry.Size == 0 {
                break;
            }
            if entry.Type == CpuSetInformation {
                // SAFETY: a `CpuSetInformation` entry holds the `CpuSet` member.
                let set = unsafe { entry.Anonymous.CpuSet };
                sets.push(CpuSet {
                    id: set.Id,
                    logical: set.LogicalProcessorIndex,
                    class: set.EfficiencyClass,
                });
            }
            offset += entry.Size as usize;
        }
        Ok(sets)
    }

    pub(super) fn use_performance_cores() -> Result<Option<Vec<u8>>, String> {
        let sets = cpu_sets()?;
        let (Some(top), Some(bottom)) = (
            sets.iter().map(|s| s.class).max(),
            sets.iter().map(|s| s.class).min(),
        ) else {
            return Ok(None);
        };
        if top == bottom {
            return Ok(None);
        }
        let fast: Vec<&CpuSet> = sets.iter().filter(|s| s.class == top).collect();
        let ids: Vec<u32> = fast.iter().map(|s| s.id).collect();
        // SAFETY: our own process's pseudo-handle and a slice of CPU set ids the system gave.
        unsafe { SetProcessDefaultCpuSets(GetCurrentProcess(), Some(&ids)) }
            .ok()
            .map_err(|e| format!("SetProcessDefaultCpuSets: {e}"))?;
        Ok(Some(fast.iter().map(|s| s.logical).collect()))
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn every_logical_processor_has_a_cpu_set() {
        let sets = super::windows_impl::cpu_sets().expect("CPU sets");
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        assert!(
            sets.len() >= logical,
            "{} CPU sets, {logical} processors",
            sets.len()
        );
    }
}
