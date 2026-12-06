//! Game executable command line.

use std::fmt;
use std::path::PathBuf;

use fe_platform::WindowMode;
use fe_platform::crash::CrashTest;
use fe_rhi::DebugLevel;

use crate::gpu::GpuArg;

/// Command-line usage text.
pub const USAGE: &str = "\
Usage: <game> [options]

Options:
  --frames <N>          Exit after N simulation ticks (default: run until closed).
  --hold-at <TICK>      The game presents tick TICK for every later frame (one moment of an
                        animated map held still, e.g. for the reference path tracer).
  --window <MODE>       windowed (default), borderless or hidden.
  --headless            No OS window at all; runs unpaced (tests, CI, servers).
  --width <PX>          Client width for windowed/hidden (default 1280).
  --height <PX>         Client height for windowed/hidden (default 720).
  --project <DIR>       Project source directory (editor builds only; default: the
                        directory the game crate was built from).
  --map <NAME>          Start on this map (logical name, e.g. Maps/Instances100k) instead of
                        the project's startup map.
  --log <FILTER>        Log filter, e.g. 'info' or 'fe_game=debug' (overrides FE_LOG).
  --gpu <ADAPTER>       auto (default: first GPU meeting the hardware baseline), an adapter
                        index, warp (software; tests without a GPU) or none. Headless runs
                        default to none. Default from FE_GPU if set.
  --vsync <on|off>      Wait for vertical blank when presenting (default: on for visible
                        windows, off for hidden windows and headless runs).
  --pace <on|off>       Run ticks in real time (default: on with a window or an agent, off
                        headless). off runs one tick per frame as fast as the machine
                        allows: fe perf uses it, since a GPU that idles between paced
                        frames changes its clocks with the load and its timings with them.
  --wait <block|spin>   How the main thread waits for the next tick (paced) and for a free
                        frame slot (default block). spin polls, so the thread never yields
                        its core: fe perf uses it, since a thread that idles for most of a
                        frame does its own work more slowly (a lower clock, another core).
  --cpu-cores <all|performance>
                        Where the process's threads may run (default all). performance
                        keeps them on the fastest cores of a hybrid CPU: the OS otherwise
                        puts a run on a performance or an efficiency core as it sees fit.
  --gpu-debug <LEVEL>   off (default), layer (D3D12 validation) or gbv (+ GPU-based
                        validation); dev/automation builds only. Default from FE_GPU_DEBUG.
  --scene-path <PATH>   How the 3D scene is drawn: visibility (default: clusters into a
                        visibility buffer, shaded in compute) or forward (indexed draws).
  --vgeo-debug <VIEW>   Visibility path debug view: off (default), clusters, levels (virtual
                        geometry LOD levels), triangles or raster (hardware or software).
  --occlusion <on|off>  Two-pass HZB occlusion culling in the visibility path (default on).
  --software-raster <on|off>
                        Rasterize clusters small on screen in compute in the visibility path
                        (default on).
  --lod-threshold <PX>  Virtual geometry LOD threshold: a cluster's error on screen, in pixels
                        (default 1).
  --page-pool <MIB>     GPU page pool for streamed virtual geometry pages, in MiB (default
                        256; root pages are resident outside it).
  --vt-cache <MIB>      Physical cache of each virtual texture format, in MiB (default 64;
                        mip tails are resident outside it).
  --vt-debug <VIEW>     Virtual texture debug view (visibility path): mip (the level samples
                        want) or residency (green: resident; yellow to red: how many levels
                        coarser the stand-in is).
  --light-debug <VIEW>  Clustered light debug view (visibility path): count (local lights in
                        each pixel's froxel, blue few to red 512).
  --shadows <on|off>    Shadows (virtual shadow maps and contact shadows, visibility path;
                        default on).
  --shadow-pool <MIB>   Physical shadow pages, in MiB (64 KiB each; default sized for the
                        window: 64 MiB at 1080p, 160 MiB at 4K).
  --shadow-cache <on|off>
                        Keep shadow pages across frames, rendering only new or invalidated
                        ones (default on; off renders every page needed every frame).
  --soft-shadows <on|off>
                        Penumbrae from the sun's angular size and local lights' radii
                        (default on; off: hard shadows).
  --contact-shadows <on|off>
                        Screen-space contact shadows towards the sun and shadowed local lights
                        (default on).
  --shadow-debug <VIEW> Sun shadow debug view: levels (the clipmap level each pixel samples,
                        darkened where shadowed).
  --ray-tracing <on|off>
                        Ray trace the scene: a BLAS per mesh and a TLAS of the instances near
                        the camera, updated every frame (default off).
  --rt-debug <VIEW>     Ray tracing debug view: instances (primary rays through the TLAS, a
                        colour per instance), shading (primary rays shaded as ray hits are)
                        or reference (the reference path tracer on the scene, accumulating
                        while nothing changes); turns ray tracing on.
  --gi <on|off>         Probe GI: a clipmap of irradiance probe grids around the camera, ray
                        traced, lights shading in place of the sky (default off; turns ray
                        tracing on).
  --gi-spacing <METRES> Metres between the finest cascade's probes (default 1).
  --gi-cascades <N>     Probe cascades, each twice as coarse, 1 to 6 (default 4).
  --gi-rays <N>         Rays each probe traces a frame, 16 to 256 (default: the quality's).
  --gi-quality <low|medium>
                        Probe GI's quality tier: low (64 rays, probes updated a third as often,
                        one GTAO slice, no ray traced reflections) or medium (default).
  --gi-cache <on|off>   GI from the world radiance cache alone (GI v2 step 1): a sparse hash
                        table of irradiance with no range limit, in place of the screen probes
                        (default: under the screen probes; on turns GI and ray tracing on).
  --gi-screen-probes <on|off>
                        Screen probes (GI v2 step 2) on top of the world radiance cache: a probe
                        per 16 x 16 pixel tile lights the view (default: on wherever GI is, except
                        with --gi-cache on or --gi-debug irradiance; off gives v1's probes).
  --gi-debug <VIEW>     GI debug view: irradiance (the probes' light on white diffuse surfaces;
                        turns probe GI on) or screen-probes (the screen probes by age and where
                        each pixel's light comes from; turns them on).
  --ao <on|off>         Ground-truth ambient occlusion (GTAO) of the ambient light, on the
                        visibility path (default: on with probe GI).
  --reflections <on|off>
                        Ray traced reflections for smooth surfaces, on the visibility path
                        (default: on with probe GI; turns ray tracing on).
  --volumetric-fog <on|off>
                        The height fog as a lit volume (sun and local light shadows, the
                        probes' light), on the visibility path (default: on with probe GI).
  --atmosphere <on|off> A physically based sky and atmosphere (default: the map's; on gives a
                        map without one the Earth's).
  --fog <on|off>        Height fog (default: the map's; on gives a map without fog a light
                        one).
  --time-of-day <HOURS> The sun's local solar time, 0 to 24 (the map's place and date, or 45°
                        north at midsummer).
  --exposure <auto|EV100>
                        Auto exposure, or a fixed camera exposure value (default: the map's).
  --tonemap <agx|aces|none>
                        The tone curve from scene light to the display (default agx; with
                        HDR on it reaches the display's peak).
  --hdr <off|scrgb|hdr10>
                        HDR output through the Windows compositor: scRGB (half floats) or
                        HDR10 (PQ, Rec. 2020); needs a display with HDR on (default off).
  --paper-white <NITS>  HDR: the luminance of SDR white (default 200).
  --peak-nits <NITS>    HDR: the display's peak luminance highlights roll off to (default 1000).
  --taa <on|off>        Temporal antialiasing (default on).
  --render-scale <S>    Render at this fraction of the window, 0.5 to 1, and let TAA upscale
                        (default 1).
  --screenshot-on-exit <PNG>
                        Save the last presented frame (automation builds only).
  --capture-frames <DIR>
                        Save every presented frame as frame_<tick>.png in DIR, for videos
                        (automation builds only; with --headless, one frame per tick).
  --gpu-capture-on-exit <DIR>
                        Write a native GPU capture of the last frame: manifest, linear HDR
                        scene color (EXR) and every other resource (automation builds, GPU
                        presenter; golden tests).
  --agent               Start the MCP agent server (automation builds only): 127.0.0.1,
                        token-protected; URL and token go to the discovery file.
  --agent-port <PORT>   Agent server port (default 0 = any free port).
  --agent-file <PATH>   Discovery file path (default: <temp>/FatEngine/agents/<project>-<pid>.json).
  --agent-tier <TIER>   observe or interact (default interact).
  --record <FILE>       Record the session (per-tick input + state checkpoints) to a
                        .fereplay file (dev/automation builds only).
  --replay <FILE>       Replay a .fereplay recording instead of live input and verify its
                        checkpoints; exit code 8 on divergence (dev/automation builds only).
  --perf-report <FILE>  Write CPU frame times and per-pass GPU timings (after a warm-up) as
                        JSON at exit (dev/automation builds; used by `fe perf`).
  --camera-path <FILE>  Move the camera along a path of keys (JSON: tick, position, yaw and
                        pitch in degrees) instead of the game's camera (dev/automation builds;
                        used by `fe gi-stability`).
  --stability-report <FILE>
                        Measure the temporal instability metric each frame (needs TAA) and
                        write it as JSON at exit (dev/automation builds; `fe gi-stability`).
  --crash-dir <DIR>     Crash report directory (default: %LOCALAPPDATA%/FatEngine/<project>/Crashes).
  --crash-test <KIND>   Crash on purpose after the first frame: panic, access-violation or
                        stack-overflow (dev/automation builds only; tests the crash handler).
  -h, --help            Show this help.";

/// `--exposure`: auto exposure, or a fixed EV100.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ExposureArg {
    Auto,
    Manual(f32),
}

/// Parsed command line.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchArgs {
    /// Stop after this many ticks; `None` = run until a quit is requested.
    pub frames: Option<u64>,
    /// `--hold-at`: the last tick presentation sees; `None` = the current one.
    pub hold_at: Option<u64>,
    pub window: WindowMode,
    pub headless: bool,
    pub width: u32,
    pub height: u32,
    pub project_dir: Option<PathBuf>,
    pub log_filter: Option<String>,
    /// `--gpu`; `None` = the default for the run (see `gpu::plan`).
    pub gpu: Option<GpuArg>,
    pub gpu_debug: Option<DebugLevel>,
    /// `--scene-path`: `forward` or `visibility`; `None` = the renderer's default.
    pub scene_path: Option<String>,
    /// `--vgeo-debug`: `off`, `clusters`, `levels` or `triangles`.
    pub vgeo_debug: Option<String>,
    /// `--occlusion`; `None` = on.
    pub occlusion: Option<bool>,
    /// `--software-raster`; `None` = on.
    pub software_raster: Option<bool>,
    /// `--lod-threshold` in pixels; `None` = the renderer's default.
    pub lod_threshold: Option<f32>,
    /// `--page-pool` in MiB; `None` = the renderer's default.
    pub page_pool_mib: Option<u32>,
    /// `--shadow-pool`: MiB of shadow pages.
    pub shadow_pool_mib: Option<u32>,
    /// `--vt-cache` in MiB; `None` = the renderer's default.
    pub vt_cache_mib: Option<u32>,
    /// `--vt-debug`: `mip` or `residency`.
    pub vt_debug: Option<String>,
    /// `--light-debug`: `count`.
    pub light_debug: Option<String>,
    /// `--shadows`; `None` = on.
    pub shadows: Option<bool>,
    /// `--shadow-cache`; `None` = on.
    pub shadow_cache: Option<bool>,
    /// `--soft-shadows`, `--contact-shadows`; `None` = on.
    pub soft_shadows: Option<bool>,
    pub contact_shadows: Option<bool>,
    /// `--shadow-debug`: `levels`.
    pub shadow_debug: Option<String>,
    /// `--ray-tracing`; `None` = off. `--rt-debug`: `instances`, `shading` or `reference`.
    pub ray_tracing: Option<bool>,
    pub rt_debug: Option<String>,
    /// `--gi`; `None` = off. `--gi-spacing`, `--gi-cascades`, `--gi-rays`: the probes'
    /// settings. `--gi-debug`: `irradiance`.
    pub gi: Option<bool>,
    pub gi_spacing: Option<f32>,
    /// `--ao`; `None` = on with probe GI.
    pub ao: Option<bool>,
    /// `--reflections`; `None` = on with probe GI.
    pub reflections: Option<bool>,
    /// `--volumetric-fog`; `None` = on with probe GI.
    pub volumetric_fog: Option<bool>,
    pub gi_cascades: Option<u32>,
    pub gi_rays: Option<u32>,
    /// `--gi-quality`; `None` = medium.
    pub gi_quality: Option<fe_render::gi::GiQuality>,
    pub gi_debug: Option<String>,
    /// `--gi-cache`; `None` = under the screen probes only.
    pub gi_cache: Option<bool>,
    /// `--gi-screen-probes`; `None` = on wherever GI is (see `scene_options`).
    pub gi_screen_probes: Option<bool>,
    /// `--atmosphere`, `--fog`; `None` = the map's.
    pub atmosphere: Option<bool>,
    pub fog: Option<bool>,
    /// `--time-of-day` in hours.
    pub time_of_day: Option<f32>,
    /// `--exposure`; `None` = the map's.
    pub exposure: Option<ExposureArg>,
    /// `--tonemap`: `agx`, `aces` or `none`; `None` = agx.
    pub tonemap: Option<String>,
    /// `--hdr`: `off`, `scrgb` or `hdr10`; `--paper-white`, `--peak-nits` in nits.
    pub hdr: Option<String>,
    pub paper_white: Option<f32>,
    pub peak_nits: Option<f32>,
    /// `--taa`; `None` = on.
    pub taa: Option<bool>,
    /// `--render-scale`; `None` = 1.
    pub render_scale: Option<f32>,
    /// `--vsync`; `None` = on for visible windows only.
    pub vsync: Option<bool>,
    /// `--pace`; `None` = paced with a window or an agent, unpaced headless.
    pub pace: Option<bool>,
    /// `--wait spin`: poll for the next tick and a free frame slot instead of blocking.
    pub wait_spin: bool,
    /// `--cpu-cores performance`: only the fastest cores.
    pub performance_cores: bool,
    pub screenshot_on_exit: Option<PathBuf>,
    /// `--capture-frames`: a PNG per presented frame in this folder.
    pub capture_frames: Option<PathBuf>,
    pub gpu_capture_on_exit: Option<PathBuf>,
    /// Start the MCP agent server.
    pub agent: bool,
    pub agent_port: u16,
    pub agent_file: Option<PathBuf>,
    /// `observe` or `interact`; validated when the server starts.
    pub agent_tier: String,
    pub crash_dir: Option<PathBuf>,
    pub perf_report: Option<PathBuf>,
    /// `--camera-path`: a camera path file replacing the game's camera.
    pub camera_path: Option<PathBuf>,
    /// `--stability-report`: where to write the temporal instability metric.
    pub stability_report: Option<PathBuf>,
    /// `--map`: overrides the project's startup map.
    pub map: Option<String>,
    pub crash_test: Option<CrashTest>,
    pub record: Option<PathBuf>,
    pub replay: Option<PathBuf>,
    pub help: bool,
}

impl Default for LaunchArgs {
    fn default() -> Self {
        LaunchArgs {
            frames: None,
            hold_at: None,
            window: WindowMode::Windowed,
            headless: false,
            width: 1280,
            height: 720,
            project_dir: None,
            log_filter: None,
            gpu: None,
            gpu_debug: None,
            scene_path: None,
            vgeo_debug: None,
            occlusion: None,
            software_raster: None,
            lod_threshold: None,
            page_pool_mib: None,
            shadow_pool_mib: None,
            vt_cache_mib: None,
            vt_debug: None,
            light_debug: None,
            shadows: None,
            shadow_cache: None,
            soft_shadows: None,
            contact_shadows: None,
            shadow_debug: None,
            ray_tracing: None,
            rt_debug: None,
            gi: None,
            gi_spacing: None,
            ao: None,
            reflections: None,
            volumetric_fog: None,
            gi_cascades: None,
            gi_rays: None,
            gi_quality: None,
            gi_debug: None,
            gi_cache: None,
            gi_screen_probes: None,
            atmosphere: None,
            fog: None,
            time_of_day: None,
            exposure: None,
            tonemap: None,
            hdr: None,
            paper_white: None,
            peak_nits: None,
            taa: None,
            render_scale: None,
            vsync: None,
            pace: None,
            wait_spin: false,
            performance_cores: false,
            screenshot_on_exit: None,
            capture_frames: None,
            gpu_capture_on_exit: None,
            agent: false,
            agent_port: 0,
            agent_file: None,
            agent_tier: "interact".to_owned(),
            crash_dir: None,
            perf_report: None,
            camera_path: None,
            stability_report: None,
            map: None,
            crash_test: None,
            record: None,
            replay: None,
            help: false,
        }
    }
}

impl LaunchArgs {
    /// Headless arguments for tests: no window, a fixed number of ticks.
    pub fn headless_ticks(frames: u64) -> LaunchArgs {
        LaunchArgs {
            frames: Some(frames),
            headless: true,
            ..LaunchArgs::default()
        }
    }
}

/// Invalid command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArgError {
    MissingValue(String),
    InvalidValue { flag: String, value: String },
    Unknown(String),
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArgError::MissingValue(flag) => write!(f, "missing value for {flag}"),
            ArgError::InvalidValue { flag, value } => {
                write!(f, "invalid value '{value}' for {flag}")
            }
            ArgError::Unknown(arg) => write!(f, "unknown argument '{arg}'"),
        }
    }
}

impl std::error::Error for ArgError {}

fn number<T: std::str::FromStr>(flag: &str, value: String) -> Result<T, ArgError> {
    value.parse().map_err(|_| ArgError::InvalidValue {
        flag: flag.to_owned(),
        value,
    })
}

/// Parses arguments (without the program name).
pub fn parse<I>(args: I) -> Result<LaunchArgs, ArgError>
where
    I: IntoIterator<Item = String>,
{
    let mut parsed = LaunchArgs::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value_for = |flag: &str| {
            args.next()
                .ok_or_else(|| ArgError::MissingValue(flag.to_owned()))
        };
        match arg.as_str() {
            "--frames" => parsed.frames = Some(number("--frames", value_for("--frames")?)?),
            "--hold-at" => parsed.hold_at = Some(number("--hold-at", value_for("--hold-at")?)?),
            "--window" => {
                let value = value_for("--window")?;
                parsed.window =
                    WindowMode::parse(&value).ok_or_else(|| ArgError::InvalidValue {
                        flag: "--window".to_owned(),
                        value,
                    })?;
            }
            "--headless" => parsed.headless = true,
            "--width" => parsed.width = number("--width", value_for("--width")?)?,
            "--height" => parsed.height = number("--height", value_for("--height")?)?,
            "--project" => parsed.project_dir = Some(PathBuf::from(value_for("--project")?)),
            "--log" => parsed.log_filter = Some(value_for("--log")?),
            "--gpu" => {
                let value = value_for("--gpu")?;
                parsed.gpu = Some(GpuArg::parse(&value).ok_or_else(|| ArgError::InvalidValue {
                    flag: "--gpu".to_owned(),
                    value,
                })?);
            }
            "--vsync" => {
                let value = value_for("--vsync")?;
                parsed.vsync = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--vsync".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--pace" => {
                let value = value_for("--pace")?;
                parsed.pace = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--pace".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--wait" => {
                let value = value_for("--wait")?;
                parsed.wait_spin = match value.as_str() {
                    "block" => false,
                    "spin" => true,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--wait".to_owned(),
                            value,
                        });
                    }
                };
            }
            "--cpu-cores" => {
                let value = value_for("--cpu-cores")?;
                parsed.performance_cores = match value.as_str() {
                    "all" => false,
                    "performance" => true,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--cpu-cores".to_owned(),
                            value,
                        });
                    }
                };
            }
            "--gpu-debug" => {
                let value = value_for("--gpu-debug")?;
                parsed.gpu_debug =
                    Some(
                        DebugLevel::parse(&value).ok_or_else(|| ArgError::InvalidValue {
                            flag: "--gpu-debug".to_owned(),
                            value,
                        })?,
                    );
            }
            "--scene-path" => {
                let value = value_for("--scene-path")?;
                if value != "forward" && value != "visibility" {
                    return Err(ArgError::InvalidValue {
                        flag: "--scene-path".to_owned(),
                        value,
                    });
                }
                parsed.scene_path = Some(value);
            }
            "--vgeo-debug" => {
                let value = value_for("--vgeo-debug")?;
                if !["off", "clusters", "levels", "triangles", "raster"].contains(&value.as_str()) {
                    return Err(ArgError::InvalidValue {
                        flag: "--vgeo-debug".to_owned(),
                        value,
                    });
                }
                parsed.vgeo_debug = Some(value);
            }
            "--occlusion" => {
                let value = value_for("--occlusion")?;
                parsed.occlusion = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--occlusion".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--software-raster" => {
                let value = value_for("--software-raster")?;
                parsed.software_raster = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--software-raster".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--lod-threshold" => {
                let value = value_for("--lod-threshold")?;
                let pixels: f32 = number("--lod-threshold", value.clone())?;
                if !pixels.is_finite() || pixels < 0.0 {
                    return Err(ArgError::InvalidValue {
                        flag: "--lod-threshold".to_owned(),
                        value,
                    });
                }
                parsed.lod_threshold = Some(pixels);
            }
            "--page-pool" => {
                let value = value_for("--page-pool")?;
                let mib: u32 = number("--page-pool", value.clone())?;
                if mib == 0 {
                    return Err(ArgError::InvalidValue {
                        flag: "--page-pool".to_owned(),
                        value,
                    });
                }
                parsed.page_pool_mib = Some(mib);
            }
            "--shadow-pool" => {
                let value = value_for("--shadow-pool")?;
                let mib: u32 = number("--shadow-pool", value.clone())?;
                if mib == 0 {
                    return Err(ArgError::InvalidValue {
                        flag: "--shadow-pool".to_owned(),
                        value,
                    });
                }
                parsed.shadow_pool_mib = Some(mib);
            }
            "--vt-cache" => {
                let value = value_for("--vt-cache")?;
                let mib: u32 = number("--vt-cache", value.clone())?;
                if mib == 0 {
                    return Err(ArgError::InvalidValue {
                        flag: "--vt-cache".to_owned(),
                        value,
                    });
                }
                parsed.vt_cache_mib = Some(mib);
            }
            "--vt-debug" => {
                let value = value_for("--vt-debug")?;
                if !matches!(value.as_str(), "mip" | "residency") {
                    return Err(ArgError::InvalidValue {
                        flag: "--vt-debug".to_owned(),
                        value,
                    });
                }
                parsed.vt_debug = Some(value);
            }
            "--light-debug" => {
                let value = value_for("--light-debug")?;
                if value != "count" {
                    return Err(ArgError::InvalidValue {
                        flag: "--light-debug".to_owned(),
                        value,
                    });
                }
                parsed.light_debug = Some(value);
            }
            "--shadows" => {
                let value = value_for("--shadows")?;
                parsed.shadows = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--shadows".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--shadow-cache" => {
                let value = value_for("--shadow-cache")?;
                parsed.shadow_cache = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--shadow-cache".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--soft-shadows" | "--contact-shadows" => {
                let value = value_for(arg.as_str())?;
                let enabled = match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: arg.clone(),
                            value,
                        });
                    }
                };
                if arg == "--soft-shadows" {
                    parsed.soft_shadows = Some(enabled);
                } else {
                    parsed.contact_shadows = Some(enabled);
                }
            }
            "--atmosphere" | "--fog" => {
                let value = value_for(arg.as_str())?;
                let enabled = match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: arg.clone(),
                            value,
                        });
                    }
                };
                if arg == "--atmosphere" {
                    parsed.atmosphere = Some(enabled);
                } else {
                    parsed.fog = Some(enabled);
                }
            }
            "--time-of-day" => {
                let value = value_for("--time-of-day")?;
                parsed.time_of_day = Some(
                    value
                        .parse::<f32>()
                        .ok()
                        .filter(|h| (0.0..=24.0).contains(h))
                        .ok_or(ArgError::InvalidValue {
                            flag: "--time-of-day".to_owned(),
                            value,
                        })?,
                );
            }
            "--exposure" => {
                let value = value_for("--exposure")?;
                parsed.exposure = Some(if value == "auto" {
                    ExposureArg::Auto
                } else {
                    ExposureArg::Manual(
                        value
                            .parse::<f32>()
                            .ok()
                            .filter(|ev| (-10.0..=25.0).contains(ev))
                            .ok_or(ArgError::InvalidValue {
                                flag: "--exposure".to_owned(),
                                value,
                            })?,
                    )
                });
            }
            "--hdr" => {
                let value = value_for("--hdr")?;
                if !matches!(value.as_str(), "off" | "scrgb" | "hdr10") {
                    return Err(ArgError::InvalidValue {
                        flag: "--hdr".to_owned(),
                        value,
                    });
                }
                parsed.hdr = Some(value);
            }
            "--paper-white" | "--peak-nits" => {
                let value = value_for(arg.as_str())?;
                let nits = value
                    .parse::<f32>()
                    .ok()
                    .filter(|n| (80.0..=10_000.0).contains(n))
                    .ok_or(ArgError::InvalidValue {
                        flag: arg.clone(),
                        value,
                    })?;
                if arg == "--paper-white" {
                    parsed.paper_white = Some(nits);
                } else {
                    parsed.peak_nits = Some(nits);
                }
            }
            "--taa" => {
                let value = value_for("--taa")?;
                parsed.taa = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--taa".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--render-scale" => {
                let value = value_for("--render-scale")?;
                parsed.render_scale = Some(
                    value
                        .parse::<f32>()
                        .ok()
                        .filter(|s| (0.5..=1.0).contains(s))
                        .ok_or(ArgError::InvalidValue {
                            flag: "--render-scale".to_owned(),
                            value,
                        })?,
                );
            }
            "--tonemap" => {
                let value = value_for("--tonemap")?;
                if !matches!(value.as_str(), "agx" | "aces" | "none") {
                    return Err(ArgError::InvalidValue {
                        flag: "--tonemap".to_owned(),
                        value,
                    });
                }
                parsed.tonemap = Some(value);
            }
            "--shadow-debug" => {
                let value = value_for("--shadow-debug")?;
                if value != "levels" {
                    return Err(ArgError::InvalidValue {
                        flag: "--shadow-debug".to_owned(),
                        value,
                    });
                }
                parsed.shadow_debug = Some(value);
            }
            "--ray-tracing" => {
                let value = value_for("--ray-tracing")?;
                parsed.ray_tracing = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--ray-tracing".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--rt-debug" => {
                let value = value_for("--rt-debug")?;
                if !["instances", "shading", "reference"].contains(&value.as_str()) {
                    return Err(ArgError::InvalidValue {
                        flag: "--rt-debug".to_owned(),
                        value,
                    });
                }
                parsed.rt_debug = Some(value);
            }
            "--gi" => {
                let value = value_for("--gi")?;
                parsed.gi = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--gi".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--reflections" => {
                let value = value_for("--reflections")?;
                parsed.reflections = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--reflections".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--volumetric-fog" => {
                let value = value_for("--volumetric-fog")?;
                parsed.volumetric_fog = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--volumetric-fog".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--ao" => {
                let value = value_for("--ao")?;
                parsed.ao = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--ao".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--gi-spacing" => {
                let value = value_for("--gi-spacing")?;
                parsed.gi_spacing = Some(
                    value
                        .parse::<f32>()
                        .ok()
                        .filter(|m| m.is_finite() && *m > 0.0)
                        .ok_or_else(|| ArgError::InvalidValue {
                            flag: "--gi-spacing".to_owned(),
                            value,
                        })?,
                );
            }
            "--gi-rays" => parsed.gi_rays = Some(number("--gi-rays", value_for("--gi-rays")?)?),
            "--gi-quality" => {
                let value = value_for("--gi-quality")?;
                parsed.gi_quality =
                    Some(fe_render::gi::GiQuality::parse(&value).ok_or_else(|| {
                        ArgError::InvalidValue {
                            flag: "--gi-quality".to_owned(),
                            value,
                        }
                    })?);
            }
            "--gi-cascades" => {
                let value = value_for("--gi-cascades")?;
                parsed.gi_cascades = Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=6).contains(n))
                        .ok_or_else(|| ArgError::InvalidValue {
                            flag: "--gi-cascades".to_owned(),
                            value,
                        })?,
                );
            }
            "--gi-cache" => {
                let value = value_for("--gi-cache")?;
                parsed.gi_cache = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--gi-cache".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--gi-screen-probes" => {
                let value = value_for("--gi-screen-probes")?;
                parsed.gi_screen_probes = Some(match value.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err(ArgError::InvalidValue {
                            flag: "--gi-screen-probes".to_owned(),
                            value,
                        });
                    }
                });
            }
            "--gi-debug" => {
                let value = value_for("--gi-debug")?;
                if value != "irradiance" && value != "screen-probes" {
                    return Err(ArgError::InvalidValue {
                        flag: "--gi-debug".to_owned(),
                        value,
                    });
                }
                parsed.gi_debug = Some(value);
            }
            "--agent" => parsed.agent = true,
            "--agent-port" => {
                parsed.agent_port = number("--agent-port", value_for("--agent-port")?)?
            }
            "--agent-file" => parsed.agent_file = Some(PathBuf::from(value_for("--agent-file")?)),
            "--agent-tier" => parsed.agent_tier = value_for("--agent-tier")?,
            "--record" => parsed.record = Some(PathBuf::from(value_for("--record")?)),
            "--replay" => parsed.replay = Some(PathBuf::from(value_for("--replay")?)),
            "--crash-dir" => parsed.crash_dir = Some(PathBuf::from(value_for("--crash-dir")?)),
            "--map" => {
                parsed.map = Some(value_for("--map")?);
            }
            "--perf-report" => {
                parsed.perf_report = Some(PathBuf::from(value_for("--perf-report")?));
            }
            "--camera-path" => {
                parsed.camera_path = Some(PathBuf::from(value_for("--camera-path")?));
            }
            "--stability-report" => {
                parsed.stability_report = Some(PathBuf::from(value_for("--stability-report")?));
            }
            "--crash-test" => {
                let value = value_for("--crash-test")?;
                parsed.crash_test =
                    Some(
                        CrashTest::parse(&value).ok_or_else(|| ArgError::InvalidValue {
                            flag: "--crash-test".to_owned(),
                            value,
                        })?,
                    );
            }
            "--gpu-capture-on-exit" => {
                parsed.gpu_capture_on_exit =
                    Some(PathBuf::from(value_for("--gpu-capture-on-exit")?));
            }
            "--screenshot-on-exit" => {
                parsed.screenshot_on_exit = Some(PathBuf::from(value_for("--screenshot-on-exit")?));
            }
            "--capture-frames" => {
                parsed.capture_frames = Some(PathBuf::from(value_for("--capture-frames")?));
            }
            "-h" | "--help" => parsed.help = true,
            _ => return Err(ArgError::Unknown(arg)),
        }
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<LaunchArgs, ArgError> {
        parse(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn defaults_run_interactively_in_a_window() {
        let args = parse_strs(&[]).expect("valid");
        assert_eq!(args, LaunchArgs::default());
        assert_eq!(args.frames, None);
        assert_eq!(args.window, WindowMode::Windowed);
        assert!(!args.headless);
    }

    #[test]
    fn all_options() {
        let args = parse_strs(&[
            "--frames",
            "10",
            "--window",
            "hidden",
            "--headless",
            "--width",
            "640",
            "--height",
            "360",
            "--project",
            "C:/p",
            "--log",
            "debug",
            "--gpu",
            "warp",
            "--gpu-debug",
            "gbv",
            "--vsync",
            "off",
            "--pace",
            "off",
            "--wait",
            "spin",
            "--cpu-cores",
            "performance",
            "-h",
        ])
        .expect("valid");
        assert_eq!(args.frames, Some(10));
        assert_eq!(args.window, WindowMode::Hidden);
        assert!(args.headless);
        assert_eq!((args.width, args.height), (640, 360));
        assert_eq!(args.project_dir, Some(PathBuf::from("C:/p")));
        assert_eq!(args.log_filter.as_deref(), Some("debug"));
        assert_eq!(args.gpu, Some(GpuArg::Use(fe_rhi::AdapterSelect::Warp)));
        assert_eq!(args.gpu_debug, Some(DebugLevel::GpuValidation));
        assert_eq!(args.vsync, Some(false));
        assert_eq!(args.pace, Some(false));
        assert!(args.wait_spin);
        assert!(args.performance_cores);
        assert!(args.help);
    }

    #[test]
    fn scene_options() {
        let args = parse_strs(&[
            "--scene-path",
            "visibility",
            "--vgeo-debug",
            "raster",
            "--occlusion",
            "off",
            "--software-raster",
            "off",
            "--lod-threshold",
            "0.5",
            "--page-pool",
            "64",
            "--vt-cache",
            "32",
            "--vt-debug",
            "residency",
            "--atmosphere",
            "on",
            "--fog",
            "off",
            "--time-of-day",
            "17.5",
            "--exposure",
            "auto",
            "--tonemap",
            "aces",
            "--taa",
            "off",
            "--render-scale",
            "0.75",
            "--hdr",
            "hdr10",
            "--paper-white",
            "250",
            "--peak-nits",
            "800",
            "--capture-frames",
            "frames",
            "--shadow-pool",
            "96",
            "--soft-shadows",
            "off",
            "--contact-shadows",
            "off",
            "--ray-tracing",
            "on",
            "--rt-debug",
            "reference",
            "--gi",
            "on",
            "--gi-spacing",
            "1.5",
            "--gi-rays",
            "192",
            "--gi-cascades",
            "5",
            "--gi-quality",
            "low",
            "--hold-at",
            "300",
            "--camera-path",
            "path.json",
            "--stability-report",
            "stability.json",
            "--gi-debug",
            "irradiance",
            "--gi-cache",
            "on",
            "--gi-screen-probes",
            "on",
            "--ao",
            "off",
            "--reflections",
            "on",
            "--volumetric-fog",
            "off",
        ])
        .expect("valid");
        assert_eq!(
            (args.ray_tracing, args.rt_debug.as_deref()),
            (Some(true), Some("reference"))
        );
        assert_eq!(
            (
                args.gi,
                args.gi_spacing,
                args.gi_rays,
                args.gi_debug.as_deref()
            ),
            (Some(true), Some(1.5), Some(192), Some("irradiance"))
        );
        assert_eq!(args.gi_cascades, Some(5));
        assert_eq!(args.gi_cache, Some(true));
        assert!(parse_strs(&["--gi-cache", "maybe"]).is_err());
        assert_eq!(args.gi_screen_probes, Some(true));
        assert!(parse_strs(&["--gi-screen-probes", "maybe"]).is_err());
        assert_eq!(args.gi_quality, Some(fe_render::gi::GiQuality::Low));
        assert_eq!(args.hold_at, Some(300));
        assert_eq!(args.camera_path, Some(PathBuf::from("path.json")));
        assert_eq!(args.stability_report, Some(PathBuf::from("stability.json")));
        assert!(parse_strs(&["--gi-quality", "epic"]).is_err());
        assert_eq!(args.ao, Some(false));
        assert_eq!(args.reflections, Some(true));
        assert!(parse_strs(&["--reflections", "yes"]).is_err());
        assert_eq!(args.volumetric_fog, Some(false));
        assert!(parse_strs(&["--volumetric-fog", "thick"]).is_err());
        assert!(parse_strs(&["--ao", "maybe"]).is_err());
        assert!(parse_strs(&["--gi-spacing", "0"]).is_err());
        assert!(parse_strs(&["--gi-cascades", "7"]).is_err());
        assert!(parse_strs(&["--gi-debug", "probes"]).is_err());
        assert_eq!(args.capture_frames, Some(PathBuf::from("frames")));
        assert_eq!(args.shadow_pool_mib, Some(96));
        assert_eq!(
            (args.soft_shadows, args.contact_shadows),
            (Some(false), Some(false))
        );
        assert_eq!(
            (args.hdr.as_deref(), args.paper_white, args.peak_nits),
            (Some("hdr10"), Some(250.0), Some(800.0))
        );
        assert_eq!((args.taa, args.render_scale), (Some(false), Some(0.75)));
        assert_eq!(args.exposure, Some(ExposureArg::Auto));
        assert_eq!(args.tonemap.as_deref(), Some("aces"));
        assert_eq!(
            parse_strs(&["--exposure", "12.5"]).expect("valid").exposure,
            Some(ExposureArg::Manual(12.5))
        );
        assert_eq!(
            (args.atmosphere, args.fog, args.time_of_day),
            (Some(true), Some(false), Some(17.5))
        );
        assert_eq!(args.vt_debug.as_deref(), Some("residency"));
        assert_eq!(args.page_pool_mib, Some(64));
        assert_eq!(args.vt_cache_mib, Some(32));
        assert_eq!(args.scene_path.as_deref(), Some("visibility"));
        assert_eq!(args.vgeo_debug.as_deref(), Some("raster"));
        assert_eq!(args.occlusion, Some(false));
        assert_eq!(args.software_raster, Some(false));
        assert_eq!(args.lod_threshold, Some(0.5));
        for bad in [
            ["--software-raster", "yes"],
            ["--lod-threshold", "-1"],
            ["--lod-threshold", "inf"],
            ["--page-pool", "0"],
            ["--vt-cache", "0"],
            ["--vt-debug", "tiles"],
            ["--vgeo-debug", "pages"],
            ["--atmosphere", "yes"],
            ["--time-of-day", "25"],
            ["--exposure", "bright"],
            ["--tonemap", "filmic"],
            ["--render-scale", "0.25"],
            ["--hdr", "dolby"],
            ["--paper-white", "20"],
        ] {
            assert!(
                matches!(parse_strs(&bad), Err(ArgError::InvalidValue { .. })),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn errors() {
        assert_eq!(
            parse_strs(&["--frames"]),
            Err(ArgError::MissingValue("--frames".to_owned()))
        );
        assert!(matches!(
            parse_strs(&["--frames", "x"]),
            Err(ArgError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_strs(&["--window", "fullscreen"]),
            Err(ArgError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_strs(&["--gpu", "fastest"]),
            Err(ArgError::InvalidValue { .. })
        ));
        assert!(matches!(
            parse_strs(&["--gpu-debug", "on"]),
            Err(ArgError::InvalidValue { .. })
        ));
        assert_eq!(
            parse_strs(&["--bogus"]),
            Err(ArgError::Unknown("--bogus".to_owned()))
        );
    }
}
