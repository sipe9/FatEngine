//! The run's GPU device: bring-up, capability check and diagnostics (M2.1). Frames are
//! presented through it by [`crate::present`] (M2.2).
//!
//! Which adapter: `--gpu` if given (`none` disables the GPU), otherwise none for `--headless`
//! runs, otherwise `FE_GPU` if set, otherwise `auto` (the first hardware adapter that meets
//! D-003). Validation: `--gpu-debug`, otherwise `FE_GPU_DEBUG`, in dev/automation builds only.

use std::fmt;
#[cfg(windows)]
use std::sync::Arc;

use fe_core::build_info::BUILD;
use fe_rhi::{AdapterSelect, DebugLevel};

use crate::args::LaunchArgs;

/// `--gpu` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuArg {
    /// `none`: no GPU device (simulation only).
    Off,
    Use(AdapterSelect),
}

impl GpuArg {
    pub fn parse(value: &str) -> Option<GpuArg> {
        match value {
            "none" | "off" => Some(GpuArg::Off),
            other => AdapterSelect::parse(other).map(GpuArg::Use),
        }
    }
}

/// What the run should create, after flags, headless mode and environment are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GpuPlan {
    pub adapter: AdapterSelect,
    pub debug: DebugLevel,
}

/// Resolves the plan; `env` looks up environment variables (injected for tests).
pub(crate) fn plan(
    args: &LaunchArgs,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Option<GpuPlan>, String> {
    let adapter = match args.gpu {
        Some(GpuArg::Off) => return Ok(None),
        Some(GpuArg::Use(select)) => select,
        None if args.headless => return Ok(None),
        None => match env("FE_GPU") {
            Some(value) => match GpuArg::parse(&value) {
                Some(GpuArg::Off) => return Ok(None),
                Some(GpuArg::Use(select)) => select,
                None => {
                    return Err(format!(
                        "invalid FE_GPU '{value}' (auto, warp, none or an adapter index)"
                    ));
                }
            },
            None => AdapterSelect::Auto,
        },
    };
    let debug = match args.gpu_debug {
        Some(level) => level,
        None if BUILD.dev_tools || BUILD.automation => match env("FE_GPU_DEBUG") {
            Some(value) => DebugLevel::parse(&value)
                .ok_or_else(|| format!("invalid FE_GPU_DEBUG '{value}' (off, layer or gbv)"))?,
            None => DebugLevel::Off,
        },
        None => DebugLevel::Off,
    };
    Ok(Some(GpuPlan { adapter, debug }))
}

/// Waiting for the GPU at shutdown longer than this means it hung.
const SHUTDOWN_TIMEOUT_MS: u32 = 10_000;

/// The run's GPU device.
pub(crate) struct Gpu {
    #[cfg(windows)]
    device: Arc<fe_rhi_d3d12::Device>,
}

impl fmt::Debug for Gpu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gpu").finish_non_exhaustive()
    }
}

impl Gpu {
    #[cfg(windows)]
    pub(crate) fn create(plan: GpuPlan) -> Result<Gpu, String> {
        let instance = fe_rhi_d3d12::Instance::new(fe_rhi::InstanceDesc {
            debug: plan.debug,
            dred: true,
        })
        .map_err(|e| e.to_string())?;
        let device = instance
            .create_device(plan.adapter)
            .map_err(|e| e.to_string())?;
        let info = device.info();
        let caps = device.capabilities();
        fe_platform::crash::set_context("gpu", info.summary());
        fe_platform::crash::set_context("gpu_debug", device.debug_level().as_str());
        tracing::info!(
            adapter = %info.name,
            kind = ?info.kind,
            vendor = ?info.vendor,
            vram_mib = info.dedicated_video_memory / (1024 * 1024),
            driver = info.driver_version.as_deref().unwrap_or("unknown"),
            feature_level = %caps.feature_level,
            shader_model = %caps.shader_model,
            raytracing = %caps.raytracing_tier,
            baseline = if device.unmet_baseline().is_empty() { "met" } else { "relaxed (warp)" },
            debug = device.debug_level().as_str(),
            backend = fe_rhi_d3d12::BACKEND,
            "gpu ready"
        );
        Ok(Gpu {
            device: Arc::new(device),
        })
    }

    #[cfg(not(windows))]
    pub(crate) fn create(_plan: GpuPlan) -> Result<Gpu, String> {
        Err(
            "no RHI backend for this platform yet (Vulkan and Metal arrive in M12); \
             run with --gpu none"
                .to_owned(),
        )
    }

    #[cfg(windows)]
    pub(crate) fn device(&self) -> &Arc<fe_rhi_d3d12::Device> {
        &self.device
    }

    /// Adapter, capabilities and validation counts (MCP `engine_info`).
    #[cfg_attr(
        not(feature = "automation"),
        allow(dead_code, reason = "automation only")
    )]
    pub(crate) fn report(&self) -> serde_json::Value {
        #[cfg(windows)]
        return self.device.report();
        #[cfg(not(windows))]
        serde_json::Value::Null
    }

    /// Waits for the GPU to finish and reports validation results. A lost device or a hang
    /// is an error (the run did not end cleanly).
    pub(crate) fn shutdown(self) -> Result<(), String> {
        #[cfg(windows)]
        {
            let idle = self.device.wait_idle(SHUTDOWN_TIMEOUT_MS);
            let v = self.device.validation();
            tracing::info!(
                validation_errors = v.failures(),
                validation_warnings = v.warnings,
                "gpu shutdown"
            );
            if let Err(e) = idle {
                fe_platform::crash::set_context("gpu_error", e.to_string());
                return Err(e.to_string());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |key| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn windowed() -> LaunchArgs {
        LaunchArgs::default()
    }

    #[test]
    fn windowed_runs_default_to_auto_without_validation() {
        let plan = plan(&windowed(), env_of(&[])).expect("valid");
        assert_eq!(
            plan,
            Some(GpuPlan {
                adapter: AdapterSelect::Auto,
                debug: DebugLevel::Off
            })
        );
    }

    #[test]
    fn headless_runs_have_no_gpu_unless_asked() {
        let headless = LaunchArgs::headless_ticks(1);
        assert_eq!(
            plan(&headless, env_of(&[("FE_GPU", "warp")])).unwrap(),
            None
        );
        let asked = LaunchArgs {
            gpu: Some(GpuArg::Use(AdapterSelect::Warp)),
            ..headless
        };
        assert_eq!(
            plan(&asked, env_of(&[])).unwrap().map(|p| p.adapter),
            Some(AdapterSelect::Warp)
        );
    }

    #[test]
    fn flags_override_the_environment() {
        let args = LaunchArgs {
            gpu: Some(GpuArg::Use(AdapterSelect::Index(1))),
            gpu_debug: Some(DebugLevel::GpuValidation),
            ..windowed()
        };
        let env = env_of(&[("FE_GPU", "warp"), ("FE_GPU_DEBUG", "layer")]);
        let plan = plan(&args, env).unwrap().unwrap();
        assert_eq!(plan.adapter, AdapterSelect::Index(1));
        assert_eq!(plan.debug, DebugLevel::GpuValidation);
        let off = LaunchArgs {
            gpu: Some(GpuArg::Off),
            ..windowed()
        };
        assert_eq!(
            super::plan(&off, env_of(&[("FE_GPU", "warp")])).unwrap(),
            None
        );
    }

    #[test]
    fn environment_selects_adapter_and_validation() {
        let plan = plan(
            &windowed(),
            env_of(&[("FE_GPU", "warp"), ("FE_GPU_DEBUG", "layer")]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(plan.adapter, AdapterSelect::Warp);
        let expected = if BUILD.dev_tools || BUILD.automation {
            DebugLevel::Layer
        } else {
            DebugLevel::Off
        };
        assert_eq!(plan.debug, expected);
        assert_eq!(
            super::plan(&windowed(), env_of(&[("FE_GPU", "none")])).unwrap(),
            None
        );
    }

    #[test]
    fn invalid_environment_values_are_errors() {
        assert!(plan(&windowed(), env_of(&[("FE_GPU", "fastest")])).is_err());
        if BUILD.dev_tools || BUILD.automation {
            assert!(plan(&windowed(), env_of(&[("FE_GPU_DEBUG", "max")])).is_err());
        }
    }

    #[test]
    fn gpu_arg_parsing() {
        assert_eq!(GpuArg::parse("none"), Some(GpuArg::Off));
        assert_eq!(
            GpuArg::parse("auto"),
            Some(GpuArg::Use(AdapterSelect::Auto))
        );
        assert_eq!(
            GpuArg::parse("0"),
            Some(GpuArg::Use(AdapterSelect::Index(0)))
        );
        assert_eq!(GpuArg::parse("best"), None);
    }
}
