//! SampleGame: the dummy game project used to test FatEngine in every run mode.
//!
//! Gameplay follows the networking ground rules from day one (docs/features/networking.md):
//! state only advances in `simulate`, from the tick's `InputCommand` and tick time, never from
//! devices or wall-clock time. `present` only reads state (rule N1).

pub mod physics_lab;

use fe_game::math::{Affine3A, Camera, Quat, Sphere, Vec3};
use fe_game::{
    BuiltinMesh, Game, GamepadAxis, InitContext, InputCommand, InstanceDesc, InstanceField, Key,
    LinearRgb, PlacedNode, PresentContext, SimContext, TimeOfDay,
};
use physics_lab::{PHYSICS_LAB_MAP, PhysicsLab, lab_camera};

/// Boot map layout constants, shared with screenshot tests (and agents, M1.5).
pub mod boot_layout {
    /// The input indicator square: top-right corner, inset by `INDICATOR_MARGIN` logical px.
    pub const INDICATOR_SIZE: f32 = 24.0;
    pub const INDICATOR_MARGIN: f32 = 16.0;
    /// Linear colors of the indicator.
    pub const INDICATOR_IDLE: [f32; 3] = [0.03, 0.03, 0.04];
    pub const INDICATOR_ACTIVE: [f32; 3] = [0.1, 0.8, 0.2];

    /// Indicator rectangle `(x, y, size)` in physical pixels for a surface of `width` px at
    /// `scale`.
    pub fn indicator_rect(width: u32, scale: f32) -> (i32, i32, u32) {
        let scale = scale.max(1.0);
        let size = (INDICATOR_SIZE * scale) as u32;
        let margin = (INDICATOR_MARGIN * scale) as i32;
        (width as i32 - margin - size as i32, margin, size)
    }
}

const TEXT: LinearRgb = [0.85, 0.87, 0.9];
const ACCENT: LinearRgb = [0.95, 0.55, 0.1];
const DIM: LinearRgb = [0.35, 0.37, 0.42];
const HEADER: LinearRgb = [0.01, 0.012, 0.018];

/// SampleGame state.
#[derive(Debug, Default)]
pub struct SampleGame {
    /// Number of simulation ticks run so far.
    pub ticks_simulated: u64,
    /// Simulated seconds, accumulated from the fixed step.
    pub sim_time: f64,
    /// Boot map input echo: what the player did most recently.
    pub echo: InputEcho,
    /// Clear color of the loaded map.
    pub clear_color: [f32; 3],
    /// Map and run mode names, for the on-screen header.
    pub map_name: String,
    pub mode: &'static str,
    /// The map's instance field (3D maps such as `Instances100k`).
    pub field: Option<InstanceField>,
    /// World bounds of the scene assets the map places (maps such as `Meshes`).
    pub placed: Option<Sphere>,
    /// `GIInterior`: its door node and its lamp's power (the map's first light).
    pub interior: Option<InteriorProps>,
    /// `PhysicsLab`: the physics demo.
    pub lab: Option<PhysicsLab>,
    /// `PhysicsLab`: its bodies outlined as debug lines (G; a view, not simulation state).
    pub show_physics: bool,
    /// Fixed step length in seconds, from `init`.
    dt: f64,
    quit: bool,
}

/// What `GIInterior`'s timeline moves: the door (turned about its hinge, the node's origin) and
/// the lamp (switched by its luminous power).
#[derive(Debug, Clone, PartialEq)]
pub struct InteriorProps {
    pub door: PlacedNode,
    pub lamp_lumens: f32,
}

/// Instances that spin every frame on 3D maps: a constant per-frame scene update, whatever the
/// field size (the M2.7 perf gate checks CPU cost stays flat).
pub const SPINNERS: u64 = 64;

/// The camera of maps that place scene assets: a slow orbit around their bounds, framing them
/// whole (60° vertical field of view).
pub fn orbit_camera(bounds: &Sphere, tick: u64) -> Camera {
    let radius = bounds.radius.max(0.1);
    let angle = tick as f32 * 0.004 + 0.6;
    let distance = radius * 2.1;
    Camera {
        position: bounds.center
            + Vec3::new(
                distance * angle.sin(),
                radius * 0.35,
                distance * angle.cos(),
            ),
        target: bounds.center,
        up: Vec3::Y,
        fov_y: 60f32.to_radians(),
        near: radius * 0.02,
        far: radius * 6.0,
    }
}

/// The scripted camera of 3D maps at `tick`: an orbit around the field's centre, a function of
/// the simulation tick only (reproducible perf runs).
pub fn flight_camera(field: &InstanceField, tick: u64) -> Camera {
    let extent = field.extent();
    let angle = tick as f32 * 0.004;
    let radius = extent * 0.4 + 20.0;
    Camera {
        position: Vec3::new(
            radius * angle.cos(),
            extent * 0.06 + 12.0,
            radius * angle.sin(),
        ),
        target: Vec3::new(0.0, 4.0, 0.0),
        up: Vec3::Y,
        fov_y: 60f32.to_radians(),
        near: 0.5,
        far: extent * 1.5 + 200.0,
    }
}

/// The map whose camera is [`vgeo_camera`] (M4.7, the virtual geometry exit demo).
pub const VGEO_FIELD_MAP: &str = "VGeoField";
/// Ticks per [`vgeo_camera`] shot; every shot ends in a camera cut.
pub const VGEO_SHOT_TICKS: u64 = 120;

/// The `VGeoField` camera at `tick`: four shots of [`VGEO_SHOT_TICKS`] each, cut hard from one
/// to the next and repeated, so streaming has to catch up after every cut
/// (virtual-geometry.md: performance targets). A function of the tick only.
///
/// The field is a 64 × 64 grid, 7 m apart and centred on the origin (`make_field.py`); low
/// shots fly along the aisles between grid cells, where no column stands, above the rocks.
pub fn vgeo_camera(tick: u64) -> Camera {
    /// The aisle between grid cells `i - 1` and `i`.
    fn aisle(i: f32) -> f32 {
        i * 7.0 - 224.0
    }
    let shot = (tick / VGEO_SHOT_TICKS) % 4;
    let t = (tick % VGEO_SHOT_TICKS) as f32 / VGEO_SHOT_TICKS as f32;
    let (position, target) = match shot {
        // Low along an aisle: full detail at the near rocks down to single pixels at the far
        // edge of the field.
        0 => {
            let p = Vec3::new(-200.0 + 30.0 * t, 4.0, aisle(20.0));
            (p, p + Vec3::new(40.0, -3.5, 9.0))
        }
        // Close to one instance, turning across it: the finest clusters.
        1 => {
            let p = Vec3::new(aisle(41.0), 3.4, aisle(41.0));
            let a = 0.2 + 1.2 * t;
            (p, p + Vec3::new(a.cos() * 4.0, -2.6, a.sin() * 4.0))
        }
        // High above, looking across the whole field: every instance coarse.
        2 => (
            Vec3::new(-180.0 + 60.0 * t, 120.0, 260.0),
            Vec3::new(0.0, 0.0, 0.0),
        ),
        // Low on a diagonal heading through another corner.
        _ => {
            let p = Vec3::new(aisle(52.0), 6.0, 170.0 - 25.0 * t);
            (p, p + Vec3::new(-25.0, -4.0, -30.0))
        }
    };
    Camera {
        position,
        target,
        up: Vec3::Y,
        fov_y: 60f32.to_radians(),
        near: 0.1,
        far: 1000.0,
    }
}

/// The map whose camera is [`vt_camera`] (M5.7, the virtual texturing exit demo).
pub const VT_GALLERY_MAP: &str = "VTGallery";
/// Ticks per [`vt_camera`] shot; every shot ends in a camera cut.
pub const VT_SHOT_TICKS: u64 = 120;

/// The `VTGallery` camera at `tick`: four still shots of [`VT_SHOT_TICKS`], cut hard from one
/// to the next and repeated. Each holds still, so how long streaming takes to catch up after
/// the cut is measurable (perf reports). The hall is 12 m wide (x), 48 m long (z) and 8 m high
/// (`make_gallery.py`). A function of the tick only.
pub fn vt_camera(tick: u64) -> Camera {
    let (position, target) = match (tick / VT_SHOT_TICKS) % 4 {
        // Standing in the hall looking down it: the floor from under the feet to the far end.
        0 => (Vec3::new(0.0, 1.7, 18.0), Vec3::new(0.0, 1.4, -24.0)),
        // Close to the left wall: its finest level.
        1 => (Vec3::new(-5.2, 2.2, -1.0), Vec3::new(-6.0, 2.0, -2.2)),
        // Looking down at the floor: the floor and its occlusion map (a stack).
        2 => (Vec3::new(2.0, 1.2, -8.0), Vec3::new(2.3, 0.0, -9.0)),
        // High in a corner: every surface at once, at coarse levels.
        _ => (Vec3::new(5.0, 7.0, 20.0), Vec3::new(-3.0, 1.0, -20.0)),
    };
    Camera {
        position,
        target,
        up: Vec3::Y,
        fov_y: 60f32.to_radians(),
        near: 0.05,
        far: 200.0,
    }
}

/// The map whose camera and sun are [`lab_shot`] (M6.9, the lighting exit demo).
pub const LIGHTING_LAB_MAP: &str = "LightingLab";
/// Ticks per [`lab_shot`] shot.
pub const LAB_SHOT_TICKS: u64 = 240;

/// One shot of the `LightingLab` script: the camera, the time of day (the sun's position) and a
/// label for perf reports.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LabShot {
    pub camera: Camera,
    pub time: TimeOfDay,
    pub label: &'static str,
}

/// The `LightingLab` script at `tick`: four shots of [`LAB_SHOT_TICKS`], repeated.
/// - `static`: a still view of the sample rows and the hall on a summer afternoon (the cached
///   sun shadow target);
/// - `pan`: the camera dollies along the rows;
/// - `rotation`: turning on the spot twice in the shot, 180° a second (the fast-rotation
///   shadow target);
/// - `dusk`: high over the courtyard after sunset, the 1,000 local lights on show (the
///   clustered lighting target).
///
/// The courtyard is centred on the origin, the hall on its north (−Z) side, the sphere rows
/// at z −2 and 1 (`make_lab.py`). A function of the tick only.
pub fn lab_shot(tick: u64) -> LabShot {
    let t = (tick % LAB_SHOT_TICKS) as f32 / LAB_SHOT_TICKS as f32;
    let afternoon = TimeOfDay {
        latitude: 45.0,
        day_of_year: 172.0,
        hour: 16.5,
        north: 0.0,
    };
    let (position, target, time, label) = match (tick / LAB_SHOT_TICKS) % 4 {
        0 => (
            Vec3::new(7.5, 2.4, 9.5),
            Vec3::new(-1.0, 0.9, -3.0),
            afternoon,
            "static",
        ),
        1 => {
            let p = Vec3::new(-9.0 + 18.0 * t, 1.6, 4.5);
            (p, p + Vec3::new(-1.5, -0.5, -6.0), afternoon, "pan")
        }
        2 => {
            let a = t * 4.0 * std::f32::consts::PI;
            let p = Vec3::new(0.0, 2.0, 4.0);
            (
                p,
                p + Vec3::new(a.sin(), -0.25, -a.cos()),
                afternoon,
                "rotation",
            )
        }
        _ => (
            Vec3::new(0.0, 15.0, 19.0),
            Vec3::new(0.0, 0.0, -3.0),
            TimeOfDay {
                hour: 21.5,
                ..afternoon
            },
            "dusk",
        ),
    };
    LabShot {
        camera: Camera {
            position,
            target,
            up: Vec3::Y,
            fov_y: 60f32.to_radians(),
            near: 0.05,
            far: 300.0,
        },
        time,
        label,
    }
}

/// The map whose camera is [`material_lab_camera`] (D-031 slice 3e): the material library and
/// baked layer stacks on the `LightingLab` samples.
pub const MATERIAL_LAB_MAP: &str = "MaterialLab";
/// Ticks of one [`material_lab_camera`] pass along the rows (10 s at 120 Hz).
pub const MATERIAL_LAB_TICKS: u64 = 1200;
/// Ticks the [`material_lab_camera`] holds still at each end (2 s).
pub const MATERIAL_LAB_HOLD: u64 = 240;

/// The `MaterialLab` camera at `tick`: a slow dolly along the two sphere rows (z −2 and 1, x
/// −6.25 to 6.25, `make_lab.py`), west to east and back, eased at the ends, from high enough
/// in front to see the back row over the front one. It holds still at each end, the first
/// hold at tick 0: the golden test captures there, as auto exposure reads its histogram back
/// a timing-dependent number of frames late, which a moving view would turn into a
/// run-to-run difference. A function of the tick only.
pub fn material_lab_camera(tick: u64) -> Camera {
    let leg = MATERIAL_LAB_HOLD + MATERIAL_LAB_TICKS;
    let at = tick % (2 * leg);
    let moving =
        |into: u64| (into.saturating_sub(MATERIAL_LAB_HOLD)) as f32 / MATERIAL_LAB_TICKS as f32;
    let t = if at < leg {
        moving(at)
    } else {
        1.0 - moving(at - leg)
    };
    let eased = t * t * (3.0 - 2.0 * t);
    let x = -5.0 + 10.0 * eased;
    Camera {
        position: Vec3::new(x, 2.6, 4.6),
        target: Vec3::new(x, 0.7, -0.5),
        up: Vec3::Y,
        fov_y: 55f32.to_radians(),
        near: 0.05,
        far: 300.0,
    }
}

/// The map whose camera is [`sponza_camera`]: the Khronos glTF sample Sponza
/// (`SourceArt/Sponza`), a test scene for GI, shadows and alpha-masked foliage.
pub const SPONZA_MAP: &str = "Sponza";
/// Ticks the [`sponza_camera`] holds still at each end of the nave (2 s at 60 Hz).
pub const SPONZA_HOLD: u64 = 120;
/// Ticks of one [`sponza_camera`] walk down the nave (20 s).
pub const SPONZA_WALK: u64 = 1200;
/// Ticks the [`sponza_camera`] takes to turn round at the end of a walk (3 s).
pub const SPONZA_TURN: u64 = 180;

/// The `Sponza` camera at `tick`: at eye height on the nave's centre line (z 0; the floor is
/// at y 0 and runs x −11.4 to 10.4 m), holding still facing east, walking east from x −9.5 to
/// 8.5, eased at the ends, turning round, and back the same way. It holds still from tick 0,
/// so a golden captured there sees a still view. A function of the tick only.
pub fn sponza_camera(tick: u64) -> Camera {
    let leg = SPONZA_HOLD + SPONZA_WALK + SPONZA_TURN;
    let at = tick % (2 * leg);
    let (back, into) = (at >= leg, at % leg);
    let ease = |t: f32| t * t * (3.0 - 2.0 * t);
    let walked =
        ease((into.saturating_sub(SPONZA_HOLD).min(SPONZA_WALK)) as f32 / SPONZA_WALK as f32);
    let turned = ease((into.saturating_sub(SPONZA_HOLD + SPONZA_WALK)) as f32 / SPONZA_TURN as f32);
    let along = if back { 1.0 - walked } else { walked };
    let position = Vec3::new(-9.5 + 18.0 * along, 1.7, 0.0);
    let yaw = (f32::from(u8::from(back)) + turned) * std::f32::consts::PI;
    Camera {
        position,
        target: position + Vec3::new(yaw.cos(), 0.18, yaw.sin()),
        up: Vec3::Y,
        fov_y: 70f32.to_radians(),
        near: 0.05,
        far: 200.0,
    }
}

/// The map whose camera is [`cornell_camera`] (M7.9, a global illumination exit demo).
pub const GI_CORNELL_MAP: &str = "GICornell";

/// The `GICornell` camera: a still view into the 5.5 m box from 3.5 m in front of its opening,
/// the light panel, both side walls and most of the floor in view. The probe clipmap centres on
/// the camera, so standing near puts the box in its finer cascades (the classic camera, 8 m out,
/// would leave it to the coarse ones). The box spans x 0 to 5.56 m, y 0 to 5.49 m and z 0 to
/// 5.59 m (`make_cornell.py`).
pub fn cornell_camera() -> Camera {
    Camera {
        position: Vec3::new(2.78, 2.73, -3.5),
        target: Vec3::new(2.78, 2.73, 5.592),
        up: Vec3::Y,
        fov_y: 65f32.to_radians(),
        near: 0.05,
        far: 50.0,
    }
}

/// The map whose camera and timeline are [`interior_camera`] and [`interior_shot`] (M7.9, a
/// global illumination exit demo).
pub const GI_INTERIOR_MAP: &str = "GIInterior";

/// Ticks of one `GIInterior` cycle (24 s at 60 Hz).
pub const INTERIOR_CYCLE: u64 = 1440;

/// One moment of `GIInterior`'s cycle: its label (`window`, `door`, `lamp`, `closed`), the
/// door's opening angle in radians and whether the lamp is on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InteriorShot {
    pub label: &'static str,
    pub door: f32,
    pub lamp: bool,
}

/// `GIInterior`'s cycle: the sun and sky through the window alone (0 to 6 s); the door opens
/// over a second (6 s) and stays open; the lamp comes on (12 s); both shut at once (18 s), so the
/// light goes back to the first shot's.
pub fn interior_shot(tick: u64) -> InteriorShot {
    let t = tick % INTERIOR_CYCLE;
    let open = std::f32::consts::FRAC_PI_2;
    match t {
        0..360 => InteriorShot {
            label: "window",
            door: 0.0,
            lamp: false,
        },
        360..720 => {
            let s = ((t - 360) as f32 / 60.0).min(1.0);
            InteriorShot {
                label: "door",
                door: open * s * s * (3.0 - 2.0 * s),
                lamp: false,
            }
        }
        720..1080 => InteriorShot {
            label: "lamp",
            door: open,
            lamp: true,
        },
        _ => InteriorShot {
            label: "closed",
            door: 0.0,
            lamp: false,
        },
    }
}

/// Where `GIInterior.fmap` places the room (its scene's translation): off the probe lattice.
/// Measured in whole spacings from the origin, the walls would lie on probe planes and the
/// furniture exactly at relocation thresholds (a tenth of a metre from probes 0.5 m apart),
/// where the last bits of a ray's hit distance decide whether a probe moves.
pub const INTERIOR_ORIGIN: Vec3 = Vec3::new(0.13, 0.07, 0.11);

/// The `GIInterior` camera: from the north-east corner at eye height, the window (west wall),
/// the door (south wall) and the floor between them in view. The room spans x 0 to 6 m, y 0 to
/// 3 m and z 0 to 5 m (`make_interior.py`) from [`INTERIOR_ORIGIN`].
pub fn interior_camera() -> Camera {
    Camera {
        position: INTERIOR_ORIGIN + Vec3::new(5.5, 1.6, 0.5),
        target: INTERIOR_ORIGIN + Vec3::new(1.5, 0.9, 4.0),
        up: Vec3::Y,
        fov_y: 70f32.to_radians(),
        near: 0.05,
        far: 100.0,
    }
}

/// The map whose camera and time of day are [`outdoor_shot`] (M7.9, a global illumination exit
/// demo).
pub const GI_OUTDOOR_MAP: &str = "GIOutdoor";

/// Ticks of one `GIOutdoor` day (48 s at 60 Hz): 6:00 to 20:00, then back to 6:00 (the sun's
/// jump starts the probes over).
pub const OUTDOOR_CYCLE: u64 = 2880;

/// Where `GIOutdoor.fmap` places the courtyard (its scene's translation): off the probe lattice,
/// as [`INTERIOR_ORIGIN`].
pub const OUTDOOR_ORIGIN: Vec3 = Vec3::new(0.13, 0.07, 0.11);

/// One moment of `GIOutdoor`'s day: the camera (still), the time of day and a label for perf
/// reports (`morning` before 10:00, `noon` to 14:00, `afternoon` to 17:30, `evening`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutdoorShot {
    pub camera: Camera,
    pub time: TimeOfDay,
    pub label: &'static str,
}

/// `GIOutdoor`'s day at `tick`: a summer day at 45° north, the sun moving evenly from 6:00 to
/// 20:00 over [`OUTDOOR_CYCLE`], seen from the courtyard's south-east, looking north-north-west
/// at the portico, the hall behind it, the terracotta wall (east), the sphere and the block. The
/// sun stays out of view until after 18:00 (at 17:30 it is at about 282° from north, 21° up): its
/// disc would outweigh the rest of the image in the reference comparison. The
/// courtyard is centred on [`OUTDOOR_ORIGIN`], the hall on its north (−Z) side
/// (`make_outdoor.py`).
pub fn outdoor_shot(tick: u64) -> OutdoorShot {
    let t = (tick % OUTDOOR_CYCLE) as f32 / OUTDOOR_CYCLE as f32;
    let hour = 6.0 + 14.0 * t;
    let label = if hour < 10.0 {
        "morning"
    } else if hour < 14.0 {
        "noon"
    } else if hour < 17.5 {
        "afternoon"
    } else {
        "evening"
    };
    OutdoorShot {
        camera: Camera {
            position: OUTDOOR_ORIGIN + Vec3::new(6.5, 1.7, 7.0),
            target: OUTDOOR_ORIGIN + Vec3::new(1.0, 2.2, -9.5),
            up: Vec3::Y,
            fov_y: 70f32.to_radians(),
            near: 0.05,
            far: 300.0,
        },
        time: TimeOfDay {
            latitude: 45.0,
            day_of_year: 172.0,
            hour,
            north: 0.0,
        },
        label,
    }
}

/// Summary of recent input, for the Boot map's on-screen echo.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct InputEcho {
    pub keys_pressed: u64,
    pub last_key: Option<Key>,
    pub keys_held: Vec<Key>,
    pub text: String,
    pub cursor: Option<(i32, i32)>,
    pub buttons_held: usize,
    pub buttons_pressed: u64,
    pub wheel: f32,
    /// Pad 0: buttons held (names) and every axis, indexed by `GamepadAxis::index`
    /// (left stick X/Y, right stick X/Y, left/right trigger).
    pub pad_buttons: Vec<String>,
    pub pad_axes: [f32; 6],
    pub pad_connected: bool,
}

impl InputEcho {
    const MAX_TEXT: usize = 48;

    fn record(&mut self, input: &InputCommand) {
        self.keys_pressed += input.keys_pressed.len() as u64;
        if let Some(key) = input.keys_pressed.iter().next_back() {
            self.last_key = Some(*key);
        }
        self.keys_held = input.keys_held.iter().copied().collect();
        self.text.push_str(&input.text);
        if self.text.len() > Self::MAX_TEXT {
            let cut = self.text.len() - Self::MAX_TEXT;
            let cut = (cut..=self.text.len())
                .find(|i| self.text.is_char_boundary(*i))
                .unwrap_or(self.text.len());
            self.text.drain(..cut);
        }
        self.cursor = input.cursor;
        self.buttons_held = input.buttons_held.len();
        self.buttons_pressed += input.buttons_pressed.len() as u64;
        self.wheel += input.wheel;
        if let Some(pad) = input.gamepad(0) {
            self.pad_connected = pad.connected;
            self.pad_buttons = pad.buttons_held.iter().map(|b| format!("{b:?}")).collect();
            self.pad_axes = GamepadAxis::ALL.map(|axis| pad.axis(axis));
        }
    }

    pub fn pad_axis(&self, axis: GamepadAxis) -> f32 {
        self.pad_axes[axis.index()]
    }

    /// Whether any key or mouse button is held right now.
    pub fn active(&self) -> bool {
        !self.keys_held.is_empty() || self.buttons_held > 0 || !self.pad_buttons.is_empty()
    }
}

impl Game for SampleGame {
    fn init(&mut self, ctx: &InitContext<'_>) {
        self.clear_color = ctx.map.settings.clear_color;
        self.map_name = ctx.map.name.clone();
        self.mode = ctx.mode.as_str();
        self.field = ctx.map.settings.instance_field.map(|f| InstanceField {
            count: f.count,
            seed: f.seed,
            spacing: f.spacing,
        });
        self.placed = ctx.placed_bounds;
        self.dt = ctx.step.dt();
        if self.map_name == PHYSICS_LAB_MAP {
            self.lab = Some(PhysicsLab::new(Some(ctx.jobs.clone())));
        }
        if self.map_name == GI_INTERIOR_MAP {
            let door = ctx.placed_nodes.iter().find(|n| n.name == "Door").cloned();
            let lamp = ctx.map.settings.lighting.lights.first().map(|l| l.lumens);
            self.interior = door
                .zip(lamp)
                .map(|(door, lamp_lumens)| InteriorProps { door, lamp_lumens });
        }
    }

    fn simulate(&mut self, ctx: &SimContext<'_>) {
        self.ticks_simulated += 1;
        self.sim_time += ctx.dt;
        self.echo.record(ctx.input);
        if ctx.input.pressed(Key::Escape) {
            self.quit = true;
        }
        if let Some(lab) = &mut self.lab {
            lab.simulate(ctx.dt, ctx.input, &lab_camera(ctx.tick.0));
            if ctx.input.pressed(Key::G) {
                self.show_physics = !self.show_physics;
            }
        }
    }

    fn wants_quit(&self) -> bool {
        self.quit
    }

    fn debug_state(&self) -> Option<fe_game::serde_json::Value> {
        let echo = &self.echo;
        let mut state = fe_game::serde_json::json!({
            "map": self.map_name,
            "mode": self.mode,
            "ticks": self.ticks_simulated,
            "sim_time": self.sim_time,
            "indicator_active": echo.active(),
            "echo": {
                "keys_held": echo.keys_held.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>(),
                "last_key": echo.last_key.map(|k| format!("{k:?}")),
                "keys_pressed": echo.keys_pressed,
                "text": echo.text,
                "cursor": echo.cursor.map(|(x, y)| [x, y]),
                "buttons_held": echo.buttons_held,
                "buttons_pressed": echo.buttons_pressed,
                "wheel": echo.wheel,
                "pad": {
                    "connected": echo.pad_connected,
                    "buttons_held": echo.pad_buttons,
                    "left_stick": [
                        echo.pad_axis(GamepadAxis::LeftX),
                        echo.pad_axis(GamepadAxis::LeftY)
                    ],
                    "right_stick": [
                        echo.pad_axis(GamepadAxis::RightX),
                        echo.pad_axis(GamepadAxis::RightY)
                    ],
                    "left_trigger": echo.pad_axis(GamepadAxis::LeftTrigger),
                    "right_trigger": echo.pad_axis(GamepadAxis::RightTrigger),
                },
            },
        });
        if let Some(lab) = &self.lab {
            state["physics"] = fe_game::serde_json::json!({
                "bodies": lab.bodies_in_play(),
                "awake": lab.active_count(),
                "thrown": lab.thrown(),
                "cycle_time": lab.cycle_time(self.dt),
                "cycles": lab.cycles(),
                "rewinds": lab.rewinds(),
                "show_physics": self.show_physics,
                "overflows": lab.overflows(),
                "step_ms": lab.step_ms,
                "state_hash": format!("{:016x}", lab.state_hash()),
            });
        }
        Some(state)
    }

    fn checkpoint(&self) -> Option<fe_game::serde_json::Value> {
        // Simulation state only (no run mode, map metadata or presentation): replays recorded
        // in one run mode must verify in the others.
        let echo = &self.echo;
        let mut checkpoint = fe_game::serde_json::json!({
            "ticks": self.ticks_simulated,
            "sim_time": self.sim_time,
            "quit": self.quit,
            "keys_held": echo.keys_held.iter().map(|k| format!("{k:?}")).collect::<Vec<_>>(),
            "last_key": echo.last_key.map(|k| format!("{k:?}")),
            "keys_pressed": echo.keys_pressed,
            "text": echo.text,
            "cursor": echo.cursor.map(|(x, y)| [x, y]),
            "buttons_held": echo.buttons_held,
            "buttons_pressed": echo.buttons_pressed,
            "wheel": echo.wheel,
            "pad_buttons": echo.pad_buttons,
            "pad_axes": echo.pad_axes,
        });
        if let Some(lab) = &self.lab {
            // Every body's exact state: replays verify the physics bit for bit.
            checkpoint["physics"] = format!("{:016x}", lab.state_hash()).into();
        }
        Some(checkpoint)
    }

    fn present(&self, ctx: &mut PresentContext<'_>) {
        if let Some(lab) = &self.lab {
            self.present_lab(lab, ctx);
            return;
        }
        if let Some(field) = &self.field {
            self.present_field(field, ctx);
            return;
        }
        if let Some(bounds) = &self.placed {
            ctx.scene.camera = if self.map_name == VGEO_FIELD_MAP {
                vgeo_camera(ctx.tick.0)
            } else if self.map_name == VT_GALLERY_MAP {
                vt_camera(ctx.tick.0)
            } else if self.map_name == LIGHTING_LAB_MAP {
                let shot = lab_shot(ctx.tick.0);
                ctx.scene.sun.direction = shot.time.sun_direction();
                ctx.scene.frame_label = Some(shot.label);
                shot.camera
            } else if self.map_name == GI_OUTDOOR_MAP {
                let shot = outdoor_shot(ctx.tick.0);
                ctx.scene.sun.direction = shot.time.sun_direction();
                ctx.scene.frame_label = Some(shot.label);
                shot.camera
            } else if self.map_name == GI_CORNELL_MAP {
                ctx.scene.frame_label = Some("still");
                cornell_camera()
            } else if self.map_name == MATERIAL_LAB_MAP {
                ctx.scene.frame_label = Some("dolly");
                material_lab_camera(ctx.tick.0)
            } else if self.map_name == SPONZA_MAP {
                ctx.scene.frame_label = Some("walk");
                sponza_camera(ctx.tick.0)
            } else if let Some(props) = &self.interior {
                let shot = interior_shot(ctx.tick.0);
                ctx.scene.frame_label = Some(shot.label);
                // Unchanged transforms and lights change nothing (`Scene::set`).
                ctx.scene.set(
                    props.door.key,
                    &InstanceDesc {
                        mesh: props.door.mesh,
                        transform: props.door.transform * Affine3A::from_rotation_y(shot.door),
                        color: [1.0; 3],
                    },
                );
                if let Some(lamp) = ctx.scene.lights.first_mut() {
                    lamp.lumens = if shot.lamp { props.lamp_lumens } else { 0.0 };
                }
                interior_camera()
            } else {
                orbit_camera(bounds, ctx.tick.0)
            };
            self.present_header(ctx);
            return;
        }
        let scale = ctx.scale.max(1.0);
        let text_size = (16.0 * scale) as u32;
        let line = (text_size as f32 * 1.45) as i32;
        let margin = (16.0 * scale) as i32;
        let (width, _) = ctx.size;
        let draw = &mut *ctx.draw;

        draw.clear(self.clear_color);
        draw.rect(0, 0, width, (line + 2 * margin) as u32, HEADER);
        draw.text(
            margin,
            margin,
            text_size,
            ACCENT,
            format!("FatEngine  ·  SampleGame  ·  {}", self.map_name),
        );

        let echo = &self.echo;
        let held = if echo.keys_held.is_empty() {
            "-".to_owned()
        } else {
            echo.keys_held
                .iter()
                .map(|k| format!("{k:?}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let lines = [
            format!(
                "mode {}   tick {}   sim {:.2}s",
                self.mode, self.ticks_simulated, self.sim_time
            ),
            format!("keys held   {held}"),
            format!(
                "last key    {}   ({} presses)",
                echo.last_key.map_or("-".to_owned(), |k| format!("{k:?}")),
                echo.keys_pressed
            ),
            format!(
                "text        {}",
                if echo.text.is_empty() {
                    "-"
                } else {
                    &echo.text
                }
            ),
            format!(
                "mouse       {}   buttons held {}   clicks {}   wheel {:+.1}",
                echo.cursor
                    .map_or("-".to_owned(), |(x, y)| format!("{x}, {y}")),
                echo.buttons_held,
                echo.buttons_pressed,
                echo.wheel
            ),
            format!(
                "gamepad     {}   buttons {}",
                if echo.pad_connected { "pad 0" } else { "-" },
                if echo.pad_buttons.is_empty() {
                    "-".to_owned()
                } else {
                    echo.pad_buttons.join(" ")
                },
            ),
            format!(
                "            L {:+.2} {:+.2}   R {:+.2} {:+.2}   LT {:.2}   RT {:.2}",
                echo.pad_axis(GamepadAxis::LeftX),
                echo.pad_axis(GamepadAxis::LeftY),
                echo.pad_axis(GamepadAxis::RightX),
                echo.pad_axis(GamepadAxis::RightY),
                echo.pad_axis(GamepadAxis::LeftTrigger),
                echo.pad_axis(GamepadAxis::RightTrigger),
            ),
        ];
        let mut y = line + 3 * margin;
        for text in lines {
            draw.text(margin, y, text_size, TEXT, text);
            y += line;
        }
        draw.text(margin, y + line / 2, text_size, DIM, "Esc quits");

        let (x, y, size) = boot_layout::indicator_rect(width, scale);
        let color = if echo.active() {
            boot_layout::INDICATOR_ACTIVE
        } else {
            boot_layout::INDICATOR_IDLE
        };
        draw.rect(x, y, size, size, color);
    }
}

impl SampleGame {
    /// `PhysicsLab`: the bodies, the orbiting camera, and a header with the physics figures.
    fn present_lab(&self, lab: &PhysicsLab, ctx: &mut PresentContext<'_>) {
        ctx.scene.camera = lab_camera(ctx.tick.0);
        lab.present(ctx.scene);
        if self.show_physics {
            lab.draw_debug(&mut ctx.scene.debug);
        }
        self.present_header(ctx);
        let scale = ctx.scale.max(1.0);
        let text_size = (16.0 * scale) as u32;
        let line = (text_size as f32 * 1.45) as i32;
        let margin = (16.0 * scale) as i32;
        let (width, _) = ctx.size;
        ctx.draw
            .rect(0, 2 * line + 2 * margin, width, (2 * line) as u32, HEADER);
        ctx.draw.text(
            margin,
            2 * line + margin,
            text_size,
            TEXT,
            format!(
                "bodies {}   awake {}   step {:.2} ms   {:.1} s of {:.0}   rewinds {}",
                lab.bodies_in_play(),
                lab.active_count(),
                lab.step_ms,
                lab.cycle_time(self.dt),
                physics_lab::CYCLE_SECONDS,
                lab.rewinds(),
            ),
        );
        ctx.draw.text(
            margin,
            3 * line + margin,
            text_size,
            DIM,
            "Space  throw a ball      R  rewind 2 s      G  physics lines",
        );
    }

    /// 3D maps: the scripted camera, the spinners, and a small header over the scene.
    fn present_field(&self, field: &InstanceField, ctx: &mut PresentContext<'_>) {
        let tick = ctx.tick.0;
        ctx.scene.camera = flight_camera(field, tick);
        for i in 0..SPINNERS {
            let phase = i as f32 / SPINNERS as f32 * std::f32::consts::TAU;
            let spin = Quat::from_rotation_y(tick as f32 * 0.03 + phase);
            let position = Vec3::new(
                phase.cos() * 12.0,
                8.0 + (phase * 3.0).sin(),
                phase.sin() * 12.0,
            );
            ctx.scene.set(
                u64::MAX - i,
                &InstanceDesc {
                    mesh: BuiltinMesh::Cube.id(),
                    transform: Affine3A::from_scale_rotation_translation(
                        Vec3::splat(1.5),
                        spin,
                        position,
                    ),
                    color: ACCENT,
                },
            );
        }
        self.present_header(ctx);
    }

    /// The header over 3D maps: map name, instance count, tick and run mode.
    fn present_header(&self, ctx: &mut PresentContext<'_>) {
        let tick = ctx.tick.0;
        let scale = ctx.scale.max(1.0);
        let text_size = (16.0 * scale) as u32;
        let line = (text_size as f32 * 1.45) as i32;
        let margin = (16.0 * scale) as i32;
        let (width, _) = ctx.size;
        ctx.draw
            .rect(0, 0, width, (2 * line + 2 * margin) as u32, HEADER);
        ctx.draw.text(
            margin,
            margin,
            text_size,
            ACCENT,
            format!("FatEngine  ·  SampleGame  ·  {}", self.map_name),
        );
        ctx.draw.text(
            margin,
            margin + line,
            text_size,
            TEXT,
            format!(
                "instances {}   tick {}   mode {}",
                ctx.scene.len(),
                tick,
                self.mode
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_game::fe_core::time::Tick;
    use fe_game::fe_platform::{DrawCmd, InputEvent};
    use fe_game::{DrawList, InputAccumulator};

    fn tick(game: &mut SampleGame, i: u64, input: &InputCommand) {
        game.simulate(&SimContext {
            tick: Tick(i),
            dt: 1.0 / 60.0,
            input,
        });
    }

    fn frame(game: &SampleGame) -> DrawList {
        let mut draw = DrawList::default();
        let mut scene = fe_game::Scene::new();
        game.present(&mut PresentContext {
            size: (1280, 720),
            scale: 1.0,
            tick: Tick(0),
            draw: &mut draw,
            scene: &mut scene,
        });
        assert!(!scene.is_active(), "the Boot map is 2D");
        draw
    }

    #[test]
    fn field_maps_fly_the_camera_and_spin_a_constant_set() {
        let field = InstanceField {
            count: 1000,
            seed: 1,
            spacing: 3.0,
        };
        let game = SampleGame {
            field: Some(field),
            map_name: "Instances1k".to_owned(),
            ..SampleGame::default()
        };
        let mut scene = fe_game::Scene::new();
        field.populate(&mut scene);
        let mut updates = Vec::new();
        scene.take_updates(usize::MAX, &mut updates);
        let mut cameras = Vec::new();
        for t in [0, 1, 2] {
            let mut draw = DrawList::default();
            game.present(&mut PresentContext {
                size: (1280, 720),
                scale: 1.0,
                tick: Tick(t),
                draw: &mut draw,
                scene: &mut scene,
            });
            assert!(!draw.cmds.iter().any(|c| matches!(c, DrawCmd::Clear(_))));
            assert_eq!(
                scene.pending_updates() as u64,
                SPINNERS,
                "only the spinners change"
            );
            updates.clear();
            scene.take_updates(usize::MAX, &mut updates);
            cameras.push(scene.camera.position);
        }
        assert_eq!(scene.len() as u64, 1000 + SPINNERS);
        assert_ne!(cameras[0], cameras[1], "the camera flies");
        assert_eq!(
            flight_camera(&field, 1).position,
            cameras[1],
            "a function of the tick"
        );
    }

    fn indicator_color(draw: &DrawList) -> [f32; 3] {
        let (x, y, size) = boot_layout::indicator_rect(1280, 1.0);
        draw.cmds
            .iter()
            .find_map(|c| match c {
                DrawCmd::Rect {
                    x: rx,
                    y: ry,
                    width,
                    color,
                    ..
                } if (*rx, *ry, *width) == (x, y, size) => Some(*color),
                _ => None,
            })
            .expect("indicator drawn")
    }

    #[test]
    fn simulate_advances_by_fixed_steps() {
        let mut game = SampleGame::default();
        let idle = InputCommand::default();
        for i in 0..60 {
            tick(&mut game, i, &idle);
        }
        assert_eq!(game.ticks_simulated, 60);
        assert!((game.sim_time - 1.0).abs() < 1e-9);
        assert!(!game.wants_quit());
    }

    #[test]
    fn echo_records_input_and_escape_quits() {
        let mut game = SampleGame::default();
        let mut acc = InputAccumulator::default();
        acc.apply(&InputEvent::KeyDown {
            key: Key::W,
            repeat: false,
        });
        acc.apply(&InputEvent::Text("w".to_owned()));
        tick(&mut game, 0, &acc.take_tick());
        assert_eq!(game.echo.keys_pressed, 1);
        assert_eq!(game.echo.last_key, Some(Key::W));
        assert_eq!(game.echo.keys_held, vec![Key::W]);
        assert_eq!(game.echo.text, "w");

        acc.apply(&InputEvent::KeyDown {
            key: Key::Escape,
            repeat: false,
        });
        tick(&mut game, 1, &acc.take_tick());
        assert!(game.wants_quit());
    }

    #[test]
    fn every_gamepad_axis_reaches_the_echo() {
        use fe_game::fe_platform::GamepadAxis as Axis;
        let mut game = SampleGame::default();
        let mut acc = InputAccumulator::default();
        for (i, axis) in Axis::ALL.into_iter().enumerate() {
            acc.apply(&InputEvent::GamepadAxisMoved {
                pad: 0,
                axis,
                value: 0.1 * (i + 1) as f32,
            });
        }
        tick(&mut game, 0, &acc.take_tick());
        for (i, axis) in Axis::ALL.into_iter().enumerate() {
            assert_eq!(game.echo.pad_axis(axis), 0.1 * (i + 1) as f32, "{axis:?}");
        }
        let texts: Vec<String> = frame(&game)
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("R +0.30 +0.40")),
            "right stick shown on screen: {texts:?}"
        );
    }

    #[test]
    fn frame_clears_to_map_color_and_echoes_input() {
        let mut game = SampleGame {
            clear_color: [0.05, 0.07, 0.1],
            map_name: "Boot".to_owned(),
            ..SampleGame::default()
        };
        let idle = frame(&game);
        assert_eq!(idle.cmds[0], DrawCmd::Clear([0.05, 0.07, 0.1]));
        assert_eq!(indicator_color(&idle), boot_layout::INDICATOR_IDLE);

        let mut acc = InputAccumulator::default();
        acc.apply(&InputEvent::KeyDown {
            key: Key::W,
            repeat: false,
        });
        tick(&mut game, 0, &acc.take_tick());
        let active = frame(&game);
        assert_eq!(indicator_color(&active), boot_layout::INDICATOR_ACTIVE);
        let texts: Vec<&str> = active
            .cmds
            .iter()
            .filter_map(|c| match c {
                DrawCmd::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("keys held   W")),
            "{texts:?}"
        );
    }

    #[test]
    fn the_interior_cycle_opens_the_door_switches_the_lamp_and_shuts_both() {
        let open = std::f32::consts::FRAC_PI_2;
        let at = |tick| interior_shot(tick);
        assert_eq!(
            (at(0).label, at(0).door, at(0).lamp),
            ("window", 0.0, false)
        );
        assert_eq!(at(360).door, 0.0);
        assert!(at(390).door > 0.0 && at(390).door < open);
        assert_eq!((at(420).door, at(420).lamp), (open, false));
        assert_eq!(
            (at(720).label, at(720).door, at(720).lamp),
            ("lamp", open, true)
        );
        assert_eq!(
            (at(1080).label, at(1080).door, at(1080).lamp),
            ("closed", 0.0, false)
        );
        assert_eq!(at(INTERIOR_CYCLE + 30), at(30));
    }

    #[test]
    fn the_sponza_walk_stays_in_the_nave_without_jumps() {
        let period = 2 * (SPONZA_HOLD + SPONZA_WALK + SPONZA_TURN);
        let forward = |c: &Camera| (c.target - c.position).normalize();
        // Still through the first hold, facing east.
        assert_eq!(sponza_camera(0), sponza_camera(SPONZA_HOLD));
        assert!(forward(&sponza_camera(0)).x > 0.9);
        // Facing west after the first turn, at the east end.
        let east = sponza_camera(SPONZA_HOLD + SPONZA_WALK + SPONZA_TURN);
        assert!(forward(&east).x < -0.9);
        assert!((east.position.x - 8.5).abs() < 1e-4);
        for tick in 0..=period {
            let (a, b) = (sponza_camera(tick), sponza_camera(tick + 1));
            assert!((-11.4..=10.4).contains(&a.position.x), "tick {tick}");
            assert!(
                a.position.distance(b.position) < 0.05,
                "tick {tick} moves too far"
            );
            assert!(
                forward(&a).dot(forward(&b)) > 0.999,
                "tick {tick} turns too fast"
            );
        }
        assert_eq!(sponza_camera(period + 7), sponza_camera(7));
    }

    #[test]
    fn the_outdoor_day_runs_from_six_to_eight_with_its_labels() {
        let at = |tick| outdoor_shot(tick);
        assert_eq!((at(0).time.hour, at(0).label), (6.0, "morning"));
        assert_eq!(at(OUTDOOR_CYCLE / 2).time.hour, 13.0);
        assert_eq!(at(OUTDOOR_CYCLE / 2).label, "noon");
        assert_eq!(at(OUTDOOR_CYCLE * 3 / 4).label, "afternoon");
        assert_eq!(at(OUTDOOR_CYCLE - 1).label, "evening");
        assert_eq!(at(OUTDOOR_CYCLE + 30), at(30));
        // The sun is up all day and moves a little each tick (no restart of the probes).
        for tick in (0..OUTDOOR_CYCLE).step_by(60) {
            let d = at(tick).time.sun_direction();
            assert!(d.y > 0.0, "tick {tick}: {d}");
            let next = at(tick + 1).time.sun_direction();
            assert!(d.dot(next) > 0.9999, "tick {tick}");
        }
    }
    #[test]
    fn the_material_lab_camera_dollies_along_the_rows_and_back() {
        let at = |tick| material_lab_camera(tick).position.x;
        let (hold, leg) = (MATERIAL_LAB_HOLD, MATERIAL_LAB_HOLD + MATERIAL_LAB_TICKS);
        assert_eq!(at(0), -5.0, "starts west");
        assert_eq!(at(hold), -5.0, "and holds there");
        assert_eq!(at(leg), 5.0, "east after one pass");
        assert_eq!(at(leg + hold), 5.0, "holds there");
        assert_eq!(at(2 * leg), -5.0, "and back");
        assert_eq!(
            at(hold + MATERIAL_LAB_TICKS / 2),
            at(leg + hold + MATERIAL_LAB_TICKS / 2)
        );
        let mut previous = at(0);
        for tick in 1..=2 * leg {
            let x = at(tick);
            assert!((x - previous).abs() < 0.02, "smooth at {tick}");
            assert!((-5.0..=5.0).contains(&x));
            previous = x;
        }
        let c = material_lab_camera(0);
        assert!(c.position.y > c.target.y, "looks down over the front row");
    }
}
