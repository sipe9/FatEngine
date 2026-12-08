//! `PhysicsLab`: the physics demo map (D-011, `fe_game::physics` on Jolt).
//!
//! A 20-second timeline, repeated: a pyramid and a tower of boxes stand on a slab; a hopper
//! drops balls onto a kinematic sweeper; cannonballs hit the pyramid at 8 s and the tower at
//! 12 s; at 20 s the lab rolls back to its first snapshot and starts over, the same every cycle.
//! Space throws a ball from the camera; R rewinds two seconds (rule N9).
//!
//! Every body is created once, at the start: the balls wait asleep in a pool under the slab
//! and come into play by being moved and woken. A body added again would get a new id, and
//! Jolt orders contacts by a hash of the ids, so a replay would no longer be bit-exact; with a
//! fixed set of bodies a snapshot is all a rewind or a new cycle needs.
//!
//! Everything advances in [`PhysicsLab::simulate`] from the tick's input (rules N1–N3);
//! [`PhysicsLab::state_hash`] goes into SampleGame's replay checkpoint, so replays verify the
//! simulation bit for bit.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use fe_game::fe_core::jobs::JobSystem;
use fe_game::math::glam::DVec3;
use fe_game::math::{Affine3A, Camera, Quat, Vec3};
use fe_game::physics::{
    BodyDesc, BodyHandle, BodyState, Motion, PhysicsSettings, PhysicsState, PhysicsWorld, Shape,
    ShapeKind, StateScope,
};
use fe_game::physics_debug::{PhysicsDebugOptions, draw_world};
use fe_game::{BuiltinMesh, DebugDraw, InputCommand, InstanceDesc, Key, LinearRgb, Scene};

/// The map's name.
pub const PHYSICS_LAB_MAP: &str = "PhysicsLab";

/// Seconds per cycle of the timeline.
pub const CYCLE_SECONDS: f64 = 20.0;
/// How far R rewinds, in seconds.
pub const REWIND_SECONDS: f64 = 2.0;
/// How far back the history for R reaches, in seconds (several presses in a row).
pub const HISTORY_SECONDS: f64 = 8.0;
/// Balls Space can have in play; the next throw takes the oldest.
pub const MAX_THROWN: usize = 24;

/// Hopper balls: one every `HOPPER_EVERY` seconds from `HOPPER_START`.
const HOPPER_START: f64 = 1.0;
const HOPPER_EVERY: f64 = 0.1;
const HOPPER_BALLS: usize = 50;
const HOPPER: DVec3 = DVec3::new(-6.0, 7.0, 1.0);
/// The sweeper: a kinematic bar turning about its middle at `SWEEPER_SPEED` rad/s.
const SWEEPER_AT: DVec3 = DVec3::new(-6.0, 0.35, 1.0);
const SWEEPER_SPEED: f64 = 0.9;
/// Where the pyramid and the tower stand.
const PYRAMID_AT: DVec3 = DVec3::new(1.0, 0.0, -3.0);
const PYRAMID_BASE: u32 = 8;
const TOWER_AT: DVec3 = DVec3::new(6.5, 0.0, 2.5);
const TOWER_HEIGHT: u32 = 10;
const BOX_HALF: f32 = 0.25;
const SHOTS: [Shot; 2] = [
    Shot {
        at: 8.0,
        from: DVec3::new(1.0, 1.2, 14.0),
        target: DVec3::new(1.0, 1.0, -3.0),
    },
    Shot {
        at: 12.0,
        from: DVec3::new(-10.0, 2.0, 12.0),
        target: DVec3::new(6.5, 2.0, 2.5),
    },
];
const SHOT_SPEED: f32 = 24.0;
const THROW_SPEED: f32 = 22.0;
/// The pool waits in a row this far below the slab; a body that falls below `LOST_Y` (off
/// the slab's edge) goes back to it.
const POOL_Y: f64 = -50.0;
const LOST_Y: f64 = -10.0;

const GROUND: LinearRgb = [0.32, 0.33, 0.35];
const SWEEPER: LinearRgb = [0.95, 0.55, 0.1];
const BOXES: [LinearRgb; 3] = [[0.72, 0.42, 0.24], [0.8, 0.62, 0.36], [0.6, 0.3, 0.2]];
const BALLS: [LinearRgb; 2] = [[0.25, 0.45, 0.75], [0.3, 0.6, 0.7]];
const CANNONBALL: LinearRgb = [0.12, 0.12, 0.13];
const THROWN: LinearRgb = [0.85, 0.2, 0.25];
/// Asleep bodies are drawn in their colour mixed this far towards grey.
const ASLEEP_FADE: f32 = 0.55;
const ASLEEP_GREY: LinearRgb = [0.42, 0.44, 0.48];

/// Scene keys of the lab's instances: the body's index under this prefix, away from the keys
/// placements and fields use.
const KEY_BASE: u64 = 0x5048_0000_0000_0000;

#[derive(Debug, Clone, Copy)]
struct Shot {
    at: f64,
    from: DVec3,
    target: DVec3,
}

/// What a body is drawn as.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Look {
    Cuboid { half: Vec3 },
    Sphere { radius: f32 },
}

#[derive(Debug, Clone, Copy)]
struct LabBody {
    handle: BodyHandle,
    look: Look,
    color: LinearRgb,
    motion: Motion,
    /// Where it waits out of play.
    pool: DVec3,
}

/// A moment R can rewind to.
#[derive(Debug, Clone)]
struct Snapshot {
    state: PhysicsState,
    lab_tick: u64,
    next_throw: usize,
}

/// The lab's state.
#[derive(Debug)]
pub struct PhysicsLab {
    world: PhysicsWorld,
    /// Every body, in the order created: ground, sweeper, four rims, the pyramid (bottom row
    /// first), the tower, then the pools: hopper balls, cannonballs, thrown balls.
    bodies: Vec<LabBody>,
    sweeper: BodyHandle,
    hopper: usize,
    cannonballs: usize,
    thrown: usize,
    /// The first moment, which every cycle rolls back to.
    start: PhysicsState,
    /// Ticks into the current cycle.
    lab_tick: u64,
    /// The thrown ball the next Space takes (counts up; the pool index is modulo its size).
    next_throw: usize,
    cycles: u64,
    rewinds: u64,
    /// Steps that ran out of room for pairs or contacts (the settings are too small).
    overflows: u64,
    /// Snapshots for R, oldest first, one every quarter second.
    history: VecDeque<Snapshot>,
    /// Wall-clock time of the last step, for the header only (never simulation state).
    pub step_ms: f32,
}

impl PhysicsLab {
    /// The lab at its first moment; its world's jobs run on `jobs`.
    pub fn new(jobs: Option<Arc<JobSystem>>) -> PhysicsLab {
        let mut world = PhysicsWorld::new(&PhysicsSettings::default(), jobs);
        let mut bodies: Vec<LabBody> = Vec::new();

        let slab = Shape::cuboid(Vec3::new(14.0, 0.5, 14.0));
        add(
            &mut world,
            &mut bodies,
            BodyDesc::static_body(slab, DVec3::new(0.0, -0.5, 0.0)),
            GROUND,
        );
        let bar = Shape::cuboid(Vec3::new(3.0, 0.3, 0.25));
        let sweeper = add(
            &mut world,
            &mut bodies,
            BodyDesc::kinematic(bar, SWEEPER_AT),
            SWEEPER,
        );
        // A low rim around the sweeper keeps its balls in play.
        for (x, z, hx, hz) in [
            (0.0, 3.6, 3.6, 0.15),
            (0.0, -3.6, 3.6, 0.15),
            (3.6, 0.0, 0.15, 3.6),
            (-3.6, 0.0, 0.15, 3.6),
        ] {
            let rim = Shape::cuboid(Vec3::new(hx, 0.3, hz));
            let at = DVec3::new(SWEEPER_AT.x + x, 0.3, SWEEPER_AT.z + z);
            add(
                &mut world,
                &mut bodies,
                BodyDesc::static_body(rim, at),
                GROUND,
            );
        }

        let cube = Shape::cuboid(Vec3::splat(BOX_HALF));
        let size = f64::from(BOX_HALF) * 2.0;
        let mut n = 0;
        for level in 0..PYRAMID_BASE {
            let row = PYRAMID_BASE - level;
            for i in 0..row {
                let x = PYRAMID_AT.x + (f64::from(i) - f64::from(row - 1) / 2.0) * (size + 0.02);
                let y = PYRAMID_AT.y + f64::from(BOX_HALF) + f64::from(level) * size;
                let desc = BodyDesc::dynamic(cube.clone(), DVec3::new(x, y, PYRAMID_AT.z));
                add(&mut world, &mut bodies, desc, BOXES[n % BOXES.len()]);
                n += 1;
            }
        }
        for level in 0..TOWER_HEIGHT {
            let turn = Quat::from_rotation_y(level as f32 * 0.25);
            let y = TOWER_AT.y + f64::from(BOX_HALF) + f64::from(level) * size;
            let desc = BodyDesc::dynamic(cube.clone(), DVec3::new(TOWER_AT.x, y, TOWER_AT.z))
                .with_rotation(turn);
            add(
                &mut world,
                &mut bodies,
                desc,
                BOXES[(level as usize + 1) % BOXES.len()],
            );
        }

        // The pools, waiting asleep under the slab.
        let hopper = bodies.len();
        for i in 0..HOPPER_BALLS {
            let radius = 0.18 + 0.06 * (((i as f64) * 0.7).sin() as f32 + 1.0);
            let desc = BodyDesc::dynamic(Shape::sphere(radius), DVec3::ZERO).with_restitution(0.3);
            add(&mut world, &mut bodies, desc, BALLS[i % BALLS.len()]);
        }
        let cannonballs = bodies.len();
        let iron = Shape::new(ShapeKind::Sphere { radius: 0.45 }, 6000.0).expect("cannonball");
        for _ in 0..SHOTS.len() {
            let desc = BodyDesc::dynamic(iron.clone(), DVec3::ZERO).with_continuous(true);
            add(&mut world, &mut bodies, desc, CANNONBALL);
        }
        let thrown = bodies.len();
        let ball = Shape::sphere(0.3);
        for _ in 0..MAX_THROWN {
            let desc = BodyDesc::dynamic(ball.clone(), DVec3::ZERO)
                .with_continuous(true)
                .with_restitution(0.2);
            add(&mut world, &mut bodies, desc, THROWN);
        }
        for body in &bodies[hopper..] {
            park(&mut world, body);
        }

        world.optimize_broadphase();
        let start = world.save_state(StateScope::All);
        PhysicsLab {
            world,
            bodies,
            sweeper,
            hopper,
            cannonballs,
            thrown,
            start,
            lab_tick: 0,
            next_throw: 0,
            cycles: 0,
            rewinds: 0,
            overflows: 0,
            history: VecDeque::new(),
            step_ms: 0.0,
        }
    }

    /// One fixed step of `dt` seconds. `camera` is where Space throws from.
    pub fn simulate(&mut self, dt: f64, input: &InputCommand, camera: &Camera) {
        let ticks = |seconds: f64| (seconds / dt).round().max(1.0) as u64;
        if input.pressed(Key::R) {
            self.rewind(ticks(REWIND_SECONDS));
        }
        if self.lab_tick >= ticks(CYCLE_SECONDS) {
            self.restart();
        }
        let every = ticks(0.25);
        if self.lab_tick.is_multiple_of(every) {
            self.record((ticks(HISTORY_SECONDS) / every + 1) as usize);
        }

        // The hopper: a ball every HOPPER_EVERY seconds, on a fixed spiral.
        if let Some(since) = self.lab_tick.checked_sub(ticks(HOPPER_START))
            && since % ticks(HOPPER_EVERY) == 0
            && ((since / ticks(HOPPER_EVERY)) as usize) < HOPPER_BALLS
        {
            let i = (since / ticks(HOPPER_EVERY)) as usize;
            let a = i as f64 * 2.4;
            let at = HOPPER + DVec3::new(a.cos() * 1.6, 0.0, a.sin() * 1.6);
            self.launch(self.hopper + i, at, Vec3::ZERO);
        }
        for (i, shot) in SHOTS.iter().enumerate() {
            if self.lab_tick == ticks(shot.at) {
                let dir = (shot.target - shot.from).normalize().as_vec3();
                self.launch(self.cannonballs + i, shot.from, dir * SHOT_SPEED);
            }
        }
        if input.pressed(Key::Space) {
            let dir = (camera.target - camera.position).normalize_or(Vec3::NEG_Z);
            let from = (camera.position + dir).as_dvec3();
            let ball = self.thrown + self.next_throw % MAX_THROWN;
            self.launch(ball, from, dir * THROW_SPEED);
            self.next_throw += 1;
        }

        // The sweeper turns on.
        let angle = (self.lab_tick + 1) as f64 * dt * SWEEPER_SPEED;
        let turn = Quat::from_rotation_y(angle as f32);
        self.world
            .move_kinematic(self.sweeper, SWEEPER_AT, turn, dt as f32);

        let started = Instant::now();
        if self.world.step(dt as f32).is_err() {
            self.overflows += 1;
        }
        self.step_ms = started.elapsed().as_secs_f32() * 1000.0;

        // What fell off the slab goes back to its pool.
        for index in 0..self.bodies.len() {
            let body = self.bodies[index];
            if body.motion == Motion::Dynamic
                && self
                    .world
                    .body(body.handle)
                    .is_some_and(|s| s.position.y < LOST_Y && s.position.y > POOL_Y + 1.0)
            {
                park(&mut self.world, &body);
            }
        }
        self.lab_tick += 1;
    }

    /// Puts body `index` into play at `at` with `velocity`.
    fn launch(&mut self, index: usize, at: DVec3, velocity: Vec3) {
        let handle = self.bodies[index].handle;
        self.world.set_transform(handle, at, Quat::IDENTITY);
        self.world.set_velocity(handle, velocity, Vec3::ZERO);
        self.world.set_active(handle, true);
    }

    /// Back to the first moment.
    fn restart(&mut self) {
        self.world
            .restore_state(&self.start)
            .expect("the lab's bodies are never removed");
        self.history.clear();
        self.lab_tick = 0;
        self.next_throw = 0;
        self.cycles += 1;
    }

    fn record(&mut self, keep: usize) {
        if self
            .history
            .back()
            .is_some_and(|s| s.lab_tick == self.lab_tick)
        {
            return; // just rewound to it
        }
        let state = self.world.save_state(StateScope::All);
        self.history.push_back(Snapshot {
            state,
            lab_tick: self.lab_tick,
            next_throw: self.next_throw,
        });
        while self.history.len() > keep {
            self.history.pop_front();
        }
    }

    /// Back `ticks`, or as far as the history reaches.
    fn rewind(&mut self, ticks: u64) {
        let target = self.lab_tick.saturating_sub(ticks);
        let index = self
            .history
            .iter()
            .rposition(|s| s.lab_tick <= target)
            .unwrap_or(0);
        let Some(snapshot) = self.history.get(index).cloned() else {
            return;
        };
        self.world
            .restore_state(&snapshot.state)
            .expect("the lab's bodies are never removed");
        self.lab_tick = snapshot.lab_tick;
        self.next_throw = snapshot.next_throw;
        self.history.truncate(index + 1);
        self.rewinds += 1;
    }

    /// Sets an instance per body in play; bodies in a pool have none.
    pub fn present(&self, scene: &mut Scene) {
        for (index, body) in self.bodies.iter().enumerate() {
            let key = KEY_BASE | index as u64;
            let Some(state) = self.in_play(body) else {
                scene.remove(key);
                continue;
            };
            let (mesh, scale) = match body.look {
                Look::Cuboid { half } => (BuiltinMesh::Cube, half * 2.0),
                Look::Sphere { radius } => (BuiltinMesh::Sphere, Vec3::splat(radius * 2.0)),
            };
            let asleep = !state.active && body.motion == Motion::Dynamic;
            let color = if asleep {
                mix(body.color, ASLEEP_GREY, ASLEEP_FADE)
            } else {
                body.color
            };
            scene.set(
                key,
                &InstanceDesc {
                    mesh: mesh.id(),
                    transform: Affine3A::from_scale_rotation_translation(
                        scale,
                        state.rotation,
                        state.position.as_vec3(),
                    ),
                    color,
                },
            );
        }
    }

    /// Every body in play outlined as debug lines, with velocity arrows.
    pub fn draw_debug(&self, debug: &mut DebugDraw) {
        draw_world(
            &self.world,
            debug,
            PhysicsDebugOptions { velocities: true },
            |handle| {
                self.world
                    .body(handle)
                    .is_some_and(|s| s.position.y > POOL_Y + 1.0)
            },
        );
    }

    fn in_play(&self, body: &LabBody) -> Option<BodyState> {
        self.world
            .body(body.handle)
            .filter(|s| s.position.y > POOL_Y + 1.0)
    }

    /// Bodies in play (not waiting in a pool).
    pub fn bodies_in_play(&self) -> usize {
        self.bodies
            .iter()
            .filter(|b| self.in_play(b).is_some())
            .count()
    }

    /// Bodies awake and moving.
    pub fn active_count(&self) -> u32 {
        self.world.active_count()
    }

    /// Thrown balls in play.
    pub fn thrown(&self) -> usize {
        self.bodies[self.thrown..]
            .iter()
            .filter(|b| self.in_play(b).is_some())
            .count()
    }

    /// Seconds into the current cycle at `dt`.
    pub fn cycle_time(&self, dt: f64) -> f64 {
        self.lab_tick as f64 * dt
    }

    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    pub fn rewinds(&self) -> u64 {
        self.rewinds
    }

    pub fn overflows(&self) -> u64 {
        self.overflows
    }

    /// The position of the pyramid's (`false`) or the tower's (`true`) top box, for tests.
    pub fn top_box(&self, tower: bool) -> DVec3 {
        let pyramid_top = 5 + (PYRAMID_BASE * (PYRAMID_BASE + 1) / 2) as usize;
        let index = if tower {
            pyramid_top + TOWER_HEIGHT as usize
        } else {
            pyramid_top
        };
        self.world
            .body(self.bodies[index].handle)
            .expect("the lab's bodies are never removed")
            .position
    }

    /// A hash of the timeline and every body's exact state (FNV-1a over the bits), for replay
    /// checkpoints and tests.
    pub fn state_hash(&self) -> u64 {
        let mut h = Fnv::default();
        h.u64(self.lab_tick);
        h.u64(self.next_throw as u64);
        for body in &self.bodies {
            let s = self
                .world
                .body(body.handle)
                .expect("the lab's bodies are never removed");
            for v in s.position.to_array() {
                h.u64(v.to_bits());
            }
            let floats = s
                .rotation
                .to_array()
                .into_iter()
                .chain(s.linear_velocity.to_array())
                .chain(s.angular_velocity.to_array());
            for v in floats {
                h.u64(u64::from(v.to_bits()));
            }
            h.u64(u64::from(s.active));
        }
        h.0
    }
}

/// Adds a body to the lab's world and list; its pool place follows from its index.
fn add(
    world: &mut PhysicsWorld,
    bodies: &mut Vec<LabBody>,
    desc: BodyDesc,
    color: LinearRgb,
) -> BodyHandle {
    let look = match desc.shape.kind() {
        ShapeKind::Cuboid { half_extents } => Look::Cuboid {
            half: *half_extents,
        },
        ShapeKind::Sphere { radius } => Look::Sphere { radius: *radius },
        other => panic!("the lab draws boxes and spheres only, not {other:?}"),
    };
    let handle = world.add_body(&desc).expect("room in the lab");
    let pool = DVec3::new(-60.0 + bodies.len() as f64 * 1.5, POOL_Y, -60.0);
    bodies.push(LabBody {
        handle,
        look,
        color,
        motion: desc.motion,
        pool,
    });
    handle
}

/// Sends a body to its pool, asleep.
fn park(world: &mut PhysicsWorld, body: &LabBody) {
    world.set_transform(body.handle, body.pool, Quat::IDENTITY);
    world.set_velocity(body.handle, Vec3::ZERO, Vec3::ZERO);
    world.set_active(body.handle, false);
}

fn mix(a: LinearRgb, b: LinearRgb, t: f32) -> LinearRgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn u64(&mut self, v: u64) {
        for byte in v.to_le_bytes() {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// The lab's camera at `tick`: a slow orbit around the slab, a function of the tick only.
pub fn lab_camera(tick: u64) -> Camera {
    let angle = tick as f32 * 0.0025 + 0.35;
    let target = Vec3::new(0.0, 1.2, 0.0);
    Camera {
        position: target + Vec3::new(angle.sin() * 17.0, 7.5, angle.cos() * 17.0),
        target,
        up: Vec3::Y,
        fov_y: 55f32.to_radians(),
        near: 0.1,
        far: 200.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_game::InputAccumulator;
    use fe_game::fe_platform::InputEvent;

    const DT: f64 = 1.0 / 60.0;

    fn run(lab: &mut PhysicsLab, ticks: u64) {
        let idle = InputCommand::default();
        for _ in 0..ticks {
            lab.simulate(DT, &idle, &lab_camera(0));
        }
    }

    fn press(lab: &mut PhysicsLab, key: Key) {
        let mut acc = InputAccumulator::default();
        acc.apply(&InputEvent::KeyDown { key, repeat: false });
        lab.simulate(DT, &acc.take_tick(), &lab_camera(0));
    }

    #[test]
    fn the_shots_knock_down_the_pyramid_then_the_tower() {
        let mut lab = PhysicsLab::new(None);
        let pyramid_h = f64::from(BOX_HALF) * f64::from(2 * PYRAMID_BASE - 1);
        let tower_h = f64::from(BOX_HALF) * f64::from(2 * TOWER_HEIGHT - 1);
        let standing = |y: f64, h: f64| (y - h).abs() < 0.05;
        run(&mut lab, (7.9 / DT) as u64);
        assert!(
            standing(lab.top_box(false).y, pyramid_h),
            "pyramid stands until 8 s"
        );
        assert!(standing(lab.top_box(true).y, tower_h), "tower stands");
        run(&mut lab, (3.6 / DT) as u64);
        assert!(
            lab.top_box(false).y < pyramid_h * 0.5,
            "pyramid down by 11.5 s"
        );
        assert!(
            standing(lab.top_box(true).y, tower_h),
            "tower stands until 12 s"
        );
        run(&mut lab, (3.5 / DT) as u64);
        assert!(lab.top_box(true).y < tower_h * 0.5, "tower down by 15 s");
        assert_eq!(lab.overflows(), 0);
    }

    #[test]
    fn every_cycle_repeats_the_first() {
        let mut lab = PhysicsLab::new(None);
        let cycle = (CYCLE_SECONDS / DT).round() as u64;
        run(&mut lab, 600);
        let first = lab.state_hash();
        run(&mut lab, cycle);
        assert_eq!(lab.cycles(), 1);
        assert_eq!(
            lab.state_hash(),
            first,
            "the same moment of the second cycle"
        );
    }

    #[test]
    fn worker_count_does_not_change_the_result() {
        let mut inline = PhysicsLab::new(None);
        let mut threaded = PhysicsLab::new(Some(Arc::new(JobSystem::new(3))));
        run(&mut inline, 700);
        run(&mut threaded, 700);
        assert_eq!(inline.state_hash(), threaded.state_hash());
    }

    #[test]
    fn space_throws_and_r_rewinds() {
        let mut lab = PhysicsLab::new(None);
        run(&mut lab, 200);
        let in_play = lab.bodies_in_play();
        press(&mut lab, Key::Space);
        assert_eq!(lab.thrown(), 1);
        assert_eq!(lab.bodies_in_play(), in_play + 1);

        // Hashes after each tick, keyed by the tick that ends.
        let mut after = std::collections::HashMap::new();
        for _ in 0..200 {
            run(&mut lab, 1);
            after.insert(lab.lab_tick, lab.state_hash());
        }
        // At 401, R goes back to the snapshot at 270 (2 s earlier, on the quarter-second
        // history), then steps: exactly what the first pass had after its tick 270.
        press(&mut lab, Key::R);
        assert_eq!(lab.rewinds(), 1);
        assert_eq!(lab.lab_tick, 271);
        assert_eq!(lab.state_hash(), after[&271]);
        assert_eq!(lab.thrown(), 1);

        // Again: back past the throw, and the ball is back in its pool.
        press(&mut lab, Key::R);
        assert_eq!(lab.rewinds(), 2);
        assert_eq!(lab.lab_tick, 151);
        assert_eq!(lab.thrown(), 0);
    }
}
