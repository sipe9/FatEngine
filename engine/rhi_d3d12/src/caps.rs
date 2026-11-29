//! Capability queries (`CheckFeatureSupport`) normalized into [`Capabilities`].

use fe_rhi::{Capabilities, Version};
use windows::Win32::Graphics::Direct3D::{
    D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_12_0,
    D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_2,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION, D3D_SHADER_MODEL, D3D12_FEATURE, D3D12_FEATURE_ARCHITECTURE1,
    D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_D3D12_OPTIONS1, D3D12_FEATURE_D3D12_OPTIONS5,
    D3D12_FEATURE_D3D12_OPTIONS6, D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_D3D12_OPTIONS9,
    D3D12_FEATURE_D3D12_OPTIONS11, D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_D3D12_OPTIONS16,
    D3D12_FEATURE_DATA_ARCHITECTURE1, D3D12_FEATURE_DATA_D3D12_OPTIONS,
    D3D12_FEATURE_DATA_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS5,
    D3D12_FEATURE_DATA_D3D12_OPTIONS6, D3D12_FEATURE_DATA_D3D12_OPTIONS7,
    D3D12_FEATURE_DATA_D3D12_OPTIONS9, D3D12_FEATURE_DATA_D3D12_OPTIONS11,
    D3D12_FEATURE_DATA_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS16,
    D3D12_FEATURE_DATA_FEATURE_LEVELS, D3D12_FEATURE_DATA_ROOT_SIGNATURE,
    D3D12_FEATURE_DATA_SHADER_MODEL, D3D12_FEATURE_FEATURE_LEVELS, D3D12_FEATURE_ROOT_SIGNATURE,
    D3D12_FEATURE_SHADER_MODEL, ID3D12Device,
};

/// One `CheckFeatureSupport` query; `None` if the runtime does not know the feature.
fn query<T: Copy>(device: &ID3D12Device, feature: D3D12_FEATURE, mut data: T) -> Option<T> {
    let size = u32::try_from(size_of::<T>()).ok()?;
    // SAFETY: `data` is the structure matching `feature` (callers pair them) and `size` is its
    // size; the runtime writes only within it.
    unsafe { device.CheckFeatureSupport(feature, (&raw mut data).cast(), size) }
        .ok()
        .map(|()| data)
}

fn options<T: Copy + Default>(device: &ID3D12Device, feature: D3D12_FEATURE) -> T {
    query(device, feature, T::default()).unwrap_or_default()
}

/// `D3D_FEATURE_LEVEL` 0xMm00 → `M.m`.
pub(crate) fn feature_level_version(level: D3D_FEATURE_LEVEL) -> Version {
    let v = level.0;
    Version::new(((v >> 12) & 0xF) as u8, ((v >> 8) & 0xF) as u8)
}

/// `D3D_SHADER_MODEL` 0xMm → `M.m`.
pub(crate) fn shader_model_version(model: D3D_SHADER_MODEL) -> Version {
    let v = model.0;
    Version::new(((v >> 4) & 0xF) as u8, (v & 0xF) as u8)
}

/// Tiers encoded as `major * 10 + minor` (ray tracing 1.1 = 11, mesh shaders 1 = 10).
pub(crate) fn decimal_tier(t: i32) -> Version {
    if t <= 0 {
        return Version::NONE;
    }
    Version::new((t / 10) as u8, (t % 10) as u8)
}

fn highest_feature_level(device: &ID3D12Device) -> Version {
    let levels = [
        D3D_FEATURE_LEVEL_12_2,
        D3D_FEATURE_LEVEL_12_1,
        D3D_FEATURE_LEVEL_12_0,
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
    ];
    let data = D3D12_FEATURE_DATA_FEATURE_LEVELS {
        NumFeatureLevels: levels.len() as u32,
        pFeatureLevelsRequested: levels.as_ptr(),
        MaxSupportedFeatureLevel: D3D_FEATURE_LEVEL::default(),
    };
    query(device, D3D12_FEATURE_FEATURE_LEVELS, data).map_or(Version::NONE, |d| {
        feature_level_version(d.MaxSupportedFeatureLevel)
    })
}

fn highest_shader_model(device: &ID3D12Device) -> Version {
    // Ask for the highest model this code can name; older runtimes reject models they do not
    // know (E_INVALIDARG), so step down until one is accepted. 0x6F leaves room for 6.10+.
    for requested in (0x60..=0x6F).rev() {
        let data = D3D12_FEATURE_DATA_SHADER_MODEL {
            HighestShaderModel: D3D_SHADER_MODEL(requested),
        };
        if let Some(d) = query(device, D3D12_FEATURE_SHADER_MODEL, data) {
            return shader_model_version(d.HighestShaderModel);
        }
    }
    Version::NONE
}

fn highest_root_signature(device: &ID3D12Device) -> Version {
    // D3D_ROOT_SIGNATURE_VERSION: 1 = 1.0, 2 = 1.1, 3 = 1.2.
    for requested in (1..=3).rev() {
        let data = D3D12_FEATURE_DATA_ROOT_SIGNATURE {
            HighestVersion: D3D_ROOT_SIGNATURE_VERSION(requested),
        };
        if let Some(d) = query(device, D3D12_FEATURE_ROOT_SIGNATURE, data) {
            return Version::new(1, (d.HighestVersion.0 - 1).max(0) as u8);
        }
    }
    Version::NONE
}

/// Everything the engine cares about, from one device.
pub(crate) fn query_capabilities(device: &ID3D12Device) -> Capabilities {
    let o: D3D12_FEATURE_DATA_D3D12_OPTIONS = options(device, D3D12_FEATURE_D3D12_OPTIONS);
    let o1: D3D12_FEATURE_DATA_D3D12_OPTIONS1 = options(device, D3D12_FEATURE_D3D12_OPTIONS1);
    let o5: D3D12_FEATURE_DATA_D3D12_OPTIONS5 = options(device, D3D12_FEATURE_D3D12_OPTIONS5);
    let o6: D3D12_FEATURE_DATA_D3D12_OPTIONS6 = options(device, D3D12_FEATURE_D3D12_OPTIONS6);
    let o7: D3D12_FEATURE_DATA_D3D12_OPTIONS7 = options(device, D3D12_FEATURE_D3D12_OPTIONS7);
    let o9: D3D12_FEATURE_DATA_D3D12_OPTIONS9 = options(device, D3D12_FEATURE_D3D12_OPTIONS9);
    let o11: D3D12_FEATURE_DATA_D3D12_OPTIONS11 = options(device, D3D12_FEATURE_D3D12_OPTIONS11);
    let o12: D3D12_FEATURE_DATA_D3D12_OPTIONS12 = options(device, D3D12_FEATURE_D3D12_OPTIONS12);
    let o16: D3D12_FEATURE_DATA_D3D12_OPTIONS16 = options(device, D3D12_FEATURE_D3D12_OPTIONS16);
    let arch: D3D12_FEATURE_DATA_ARCHITECTURE1 = options(device, D3D12_FEATURE_ARCHITECTURE1);
    let sampler_feedback = o7.SamplerFeedbackTier.0; // 0, 90 (0.9) or 100 (1.0)
    Capabilities {
        feature_level: highest_feature_level(device),
        shader_model: highest_shader_model(device),
        resource_binding_tier: o.ResourceBindingTier.0.clamp(0, 255) as u8,
        mesh_shader_tier: decimal_tier(o7.MeshShaderTier.0).major,
        raytracing_tier: decimal_tier(o5.RaytracingTier.0),
        atomic_int64_typed_resource: o9.AtomicInt64OnTypedResourceSupported.as_bool(),
        atomic_int64_descriptor_heap_resource: o11
            .AtomicInt64OnDescriptorHeapResourceSupported
            .as_bool(),
        atomic_int64_group_shared: o9.AtomicInt64OnGroupSharedSupported.as_bool(),
        enhanced_barriers: o12.EnhancedBarriersSupported.as_bool(),
        sampler_feedback_tier: if sampler_feedback <= 0 {
            Version::NONE
        } else {
            Version::new(
                (sampler_feedback / 100) as u8,
                ((sampler_feedback % 100) / 10) as u8,
            )
        },
        variable_shading_rate_tier: o6.VariableShadingRateTier.0.clamp(0, 255) as u8,
        wave_ops: o1.WaveOps.as_bool(),
        wave_lane_count_min: o1.WaveLaneCountMin,
        wave_lane_count_max: o1.WaveLaneCountMax,
        gpu_upload_heap: o16.GPUUploadHeapSupported.as_bool(),
        uma: arch.UMA.as_bool(),
        highest_root_signature: highest_root_signature(device),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_decoding() {
        assert_eq!(
            feature_level_version(D3D_FEATURE_LEVEL_12_2),
            Version::new(12, 2)
        );
        assert_eq!(
            feature_level_version(D3D_FEATURE_LEVEL_11_0),
            Version::new(11, 0)
        );
        assert_eq!(
            shader_model_version(D3D_SHADER_MODEL(0x66)),
            Version::new(6, 6)
        );
        assert_eq!(
            shader_model_version(D3D_SHADER_MODEL(0x6A)),
            Version::new(6, 10)
        );
        assert_eq!(decimal_tier(11), Version::new(1, 1));
        assert_eq!(decimal_tier(10), Version::new(1, 0));
        assert_eq!(decimal_tier(0), Version::NONE);
    }
}
