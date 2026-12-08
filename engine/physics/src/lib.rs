//! Rigid-body physics (D-011): bodies, stepping, queries and rollback state.
//!
//! This is the only physics API game and engine code use. Jolt Physics does the work behind it
//! (`fe_physics_jolt`); nothing here names Jolt, so the backend can change without touching
//! callers.
//!
//! - Positions are `DVec3` (D-014): a world stays exact far from its origin. Everything else
//!   (rotations, velocities, shape sizes) is `f32`, relative to the body.
//! - A world steps on the game's fixed tick ([`PhysicsWorld::step`]). Given a [`JobSystem`] it
//!   runs its jobs there; the result is the same bit for bit whatever the worker count.
//! - [`PhysicsWorld::save_state`] and [`PhysicsWorld::restore_state`] snapshot and roll back
//!   everything or a chosen set of bodies (networking rule N9).
//! - Methods that change the world take `&mut self`; state reads and queries take `&self` and may
//!   run on several threads at once.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use fe_core::jobs::JobSystem;
use fe_math::glam::DVec3;
use fe_math::{Quat, Vec3};
use fe_physics_jolt as jolt;

/// Density shapes get unless told otherwise: water, in kg/m³.
pub const DEFAULT_DENSITY: f32 = 1000.0;

/// How much a box's and a hull's edges are rounded, in metres. Rounding makes their collision
/// cheaper and steadier; Jolt shrinks it for shapes too small to carry it.
pub const CONVEX_RADIUS: f32 = 0.05;

/// How large a world may grow, and how it steps.
#[derive(Debug, Clone)]
pub struct PhysicsSettings {
    /// Bodies the world can hold, static ones included.
    pub max_bodies: u32,
    /// Pairs of bodies whose bounds overlap, per step.
    pub max_body_pairs: u32,
    /// Contacts between bodies, per step.
    pub max_contact_constraints: u32,
    /// Per-step scratch memory in bytes; beyond it the step falls back to the heap.
    pub temp_allocator_bytes: u32,
    pub gravity: Vec3,
    /// Collision passes per step; raise it for fast bodies at a slow tick.
    pub collision_steps: u32,
}

impl Default for PhysicsSettings {
    fn default() -> PhysicsSettings {
        PhysicsSettings {
            max_bodies: 65536,
            max_body_pairs: 65536,
            max_contact_constraints: 32768,
            temp_allocator_bytes: 32 << 20,
            gravity: Vec3::new(0.0, -9.81, 0.0),
            collision_steps: 1,
        }
    }
}

/// How a body moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Motion {
    /// Never moves; other bodies collide with it.
    Static,
    /// Moved by the game ([`PhysicsWorld::move_kinematic`]); pushes dynamic bodies, is not pushed.
    Kinematic,
    /// Moved by the simulation.
    Dynamic,
}

/// What a [`Shape`] is, in its own space (centred on its origin).
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeKind {
    Cuboid {
        half_extents: Vec3,
    },
    Sphere {
        radius: f32,
    },
    /// Along Y: a cylinder of `half_height` with hemispheres of `radius` on its ends.
    Capsule {
        half_height: f32,
        radius: f32,
    },
    /// The hull of these points.
    ConvexHull {
        points: Arc<[Vec3]>,
    },
}

/// A collision shape. Immutable and cheap to clone: clones share one shape, and many bodies can
/// use the same one.
#[derive(Clone)]
pub struct Shape {
    raw: jolt::Shape,
    kind: ShapeKind,
    density: f32,
}

impl Shape {
    /// A shape of `kind` with `density` (kg/m³); `None` when it has no volume or the density is
    /// not positive.
    pub fn new(kind: ShapeKind, density: f32) -> Option<Shape> {
        let raw = match &kind {
            ShapeKind::Cuboid { half_extents } => {
                jolt::Shape::cuboid(half_extents.to_array(), CONVEX_RADIUS, density)
            }
            ShapeKind::Sphere { radius } => jolt::Shape::sphere(*radius, density),
            ShapeKind::Capsule {
                half_height,
                radius,
            } => jolt::Shape::capsule(*half_height, *radius, density),
            ShapeKind::ConvexHull { points } => {
                let points: Vec<[f32; 3]> = points.iter().map(|p| p.to_array()).collect();
                jolt::Shape::convex_hull(&points, CONVEX_RADIUS, density)
            }
        }?;
        Some(Shape { raw, kind, density })
    }

    /// A box of [`DEFAULT_DENSITY`]. Panics unless every half extent is positive.
    pub fn cuboid(half_extents: Vec3) -> Shape {
        Shape::new(ShapeKind::Cuboid { half_extents }, DEFAULT_DENSITY)
            .unwrap_or_else(|| panic!("cuboid half extents must be positive, got {half_extents}"))
    }

    /// A sphere of [`DEFAULT_DENSITY`]. Panics unless the radius is positive.
    pub fn sphere(radius: f32) -> Shape {
        Shape::new(ShapeKind::Sphere { radius }, DEFAULT_DENSITY)
            .unwrap_or_else(|| panic!("sphere radius must be positive, got {radius}"))
    }

    /// A capsule along Y of [`DEFAULT_DENSITY`]. Panics unless both sizes are positive.
    pub fn capsule(half_height: f32, radius: f32) -> Shape {
        Shape::new(
            ShapeKind::Capsule {
                half_height,
                radius,
            },
            DEFAULT_DENSITY,
        )
        .unwrap_or_else(|| {
            panic!("capsule sizes must be positive, got half height {half_height}, radius {radius}")
        })
    }

    /// The convex hull of `points`, of [`DEFAULT_DENSITY`]; `None` when they span no volume.
    pub fn convex_hull(points: &[Vec3]) -> Option<Shape> {
        Shape::new(
            ShapeKind::ConvexHull {
                points: points.into(),
            },
            DEFAULT_DENSITY,
        )
    }

    pub fn kind(&self) -> &ShapeKind {
        &self.kind
    }

    pub fn density(&self) -> f32 {
        self.density
    }
}

impl fmt::Debug for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shape")
            .field("kind", &self.kind)
            .field("density", &self.density)
            .finish()
    }
}

/// A body to add to a world. Start from [`BodyDesc::dynamic`], [`BodyDesc::static_body`] or
/// [`BodyDesc::kinematic`] and set what differs.
#[derive(Debug, Clone)]
pub struct BodyDesc {
    pub shape: Shape,
    pub position: DVec3,
    pub rotation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    pub motion: Motion,
    pub friction: f32,
    /// Bounciness, 0 (none) to 1.
    pub restitution: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    /// Scales gravity for this body; 0 floats.
    pub gravity_factor: f32,
    /// Whether the body may fall asleep when it comes to rest. Asleep it costs nothing until
    /// something touches it.
    pub allow_sleeping: bool,
    /// Sweeps the body along its motion each step so a fast one cannot pass through thin walls.
    pub continuous: bool,
    /// The game's own value, handed back in query hits.
    pub user_data: u64,
}

impl BodyDesc {
    fn new(shape: Shape, position: DVec3, motion: Motion) -> BodyDesc {
        BodyDesc {
            shape,
            position,
            rotation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            motion,
            friction: 0.5,
            restitution: 0.0,
            linear_damping: 0.05,
            angular_damping: 0.05,
            gravity_factor: 1.0,
            allow_sleeping: true,
            continuous: false,
            user_data: 0,
        }
    }

    pub fn dynamic(shape: Shape, position: DVec3) -> BodyDesc {
        BodyDesc::new(shape, position, Motion::Dynamic)
    }

    pub fn static_body(shape: Shape, position: DVec3) -> BodyDesc {
        BodyDesc::new(shape, position, Motion::Static)
    }

    pub fn kinematic(shape: Shape, position: DVec3) -> BodyDesc {
        BodyDesc::new(shape, position, Motion::Kinematic)
    }

    pub fn with_rotation(mut self, rotation: Quat) -> BodyDesc {
        self.rotation = rotation;
        self
    }

    pub fn with_velocity(mut self, linear: Vec3, angular: Vec3) -> BodyDesc {
        self.linear_velocity = linear;
        self.angular_velocity = angular;
        self
    }

    pub fn with_friction(mut self, friction: f32) -> BodyDesc {
        self.friction = friction;
        self
    }

    pub fn with_restitution(mut self, restitution: f32) -> BodyDesc {
        self.restitution = restitution;
        self
    }

    pub fn with_continuous(mut self, continuous: bool) -> BodyDesc {
        self.continuous = continuous;
        self
    }

    pub fn with_user_data(mut self, user_data: u64) -> BodyDesc {
        self.user_data = user_data;
        self
    }
}

/// Names a body in one world. A removed body's handle names nothing, even after its slot is
/// reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyHandle(u32);

impl BodyHandle {
    /// The backend's id, for logs and saved state.
    pub fn raw(self) -> u32 {
        self.0
    }
}

/// A body's simulated state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyState {
    pub position: DVec3,
    pub rotation: Quat,
    pub linear_velocity: Vec3,
    pub angular_velocity: Vec3,
    /// False while the body sleeps (and always for static bodies).
    pub active: bool,
}

/// The closest hit of a ray or shape cast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub body: BodyHandle,
    /// How far along the cast, 0 to 1.
    pub fraction: f32,
    /// Where the surfaces touch, in world space.
    pub point: DVec3,
    /// The hit surface's normal, pointing out of the body hit.
    pub normal: Vec3,
    /// For a shape cast that starts inside a body, how deep; otherwise 0.
    pub penetration: f32,
    /// The body's [`BodyDesc::user_data`].
    pub user_data: u64,
}

impl From<jolt::Hit> for Hit {
    fn from(h: jolt::Hit) -> Hit {
        Hit {
            body: BodyHandle(h.body),
            fraction: h.fraction,
            point: DVec3::from_array(h.point),
            normal: Vec3::from_array(h.normal),
            penetration: h.penetration,
            user_data: h.user_data,
        }
    }
}

/// A step ran out of room for some of its work and dropped it; the world's settings are too
/// small for the scene. The step still completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StepOverflow {
    pub manifold_cache: bool,
    pub body_pairs: bool,
    pub contact_constraints: bool,
}

impl fmt::Display for StepOverflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if self.manifold_cache {
            parts.push("contact manifold cache");
        }
        if self.body_pairs {
            parts.push("body pairs (max_body_pairs)");
        }
        if self.contact_constraints {
            parts.push("contacts (max_contact_constraints)");
        }
        write!(f, "physics step overflowed: {}", parts.join(", "))
    }
}

impl std::error::Error for StepOverflow {}

/// Which bodies a snapshot holds.
#[derive(Debug, Clone, Copy)]
pub enum StateScope<'a> {
    /// The whole simulation.
    All,
    /// These bodies and the contacts that touch them; the rest of the world is left alone.
    Bodies(&'a [BodyHandle]),
}

/// A snapshot from [`PhysicsWorld::save_state`]. It names the bodies it holds, so it restores
/// only into the world it came from.
#[derive(Clone, PartialEq, Eq)]
pub struct PhysicsState {
    bytes: Vec<u8>,
}

impl PhysicsState {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for PhysicsState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhysicsState")
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// A snapshot did not fit the world: a body it holds has been removed since it was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreError;

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("physics snapshot does not match the world's bodies")
    }
}

impl std::error::Error for RestoreError {}

/// A world of rigid bodies.
#[derive(Debug)]
pub struct PhysicsWorld {
    raw: jolt::World,
    collision_steps: u32,
    /// Every body's shape and motion, in handle order (debug drawing, tools).
    bodies: BTreeMap<BodyHandle, (Shape, Motion)>,
}

impl PhysicsWorld {
    /// A world whose step runs its jobs on `jobs`, or all on the stepping thread with `None`.
    pub fn new(settings: &PhysicsSettings, jobs: Option<Arc<JobSystem>>) -> PhysicsWorld {
        let desc = jolt::WorldDesc {
            max_bodies: settings.max_bodies,
            max_body_pairs: settings.max_body_pairs,
            max_contact_constraints: settings.max_contact_constraints,
            temp_allocator_bytes: settings.temp_allocator_bytes,
            gravity: settings.gravity.to_array(),
        };
        PhysicsWorld {
            raw: jolt::World::new(&desc, jobs),
            collision_steps: settings.collision_steps.max(1),
            bodies: BTreeMap::new(),
        }
    }

    /// Advances the world by `dt` seconds: one fixed tick.
    pub fn step(&mut self, dt: f32) -> Result<(), StepOverflow> {
        let bits = self.raw.step(dt, self.collision_steps);
        if bits == 0 {
            Ok(())
        } else {
            Err(StepOverflow {
                manifold_cache: bits & 1 != 0,
                body_pairs: bits & 2 != 0,
                contact_constraints: bits & 4 != 0,
            })
        }
    }

    /// Adds a body; `None` when the world is full.
    pub fn add_body(&mut self, desc: &BodyDesc) -> Option<BodyHandle> {
        let raw = jolt::BodyDesc {
            shape: &desc.shape.raw,
            position: desc.position.to_array(),
            rotation: desc.rotation.to_array(),
            linear_velocity: desc.linear_velocity.to_array(),
            angular_velocity: desc.angular_velocity.to_array(),
            motion: match desc.motion {
                Motion::Static => jolt::Motion::Static,
                Motion::Kinematic => jolt::Motion::Kinematic,
                Motion::Dynamic => jolt::Motion::Dynamic,
            },
            friction: desc.friction,
            restitution: desc.restitution,
            linear_damping: desc.linear_damping,
            angular_damping: desc.angular_damping,
            gravity_factor: desc.gravity_factor,
            allow_sleeping: desc.allow_sleeping,
            continuous: desc.continuous,
            activate: desc.motion != Motion::Static,
            user_data: desc.user_data,
        };
        let handle = self.raw.create_body(&raw).map(BodyHandle)?;
        self.bodies
            .insert(handle, (desc.shape.clone(), desc.motion));
        Some(handle)
    }

    /// Removes a body. A handle that names no body is ignored.
    pub fn remove_body(&mut self, body: BodyHandle) {
        self.raw.destroy_body(body.0);
        self.bodies.remove(&body);
    }

    /// Every body with its shape and motion, in handle order.
    pub fn bodies(&self) -> impl Iterator<Item = (BodyHandle, &Shape, Motion)> + '_ {
        self.bodies
            .iter()
            .map(|(handle, (shape, motion))| (*handle, shape, *motion))
    }

    /// Rebuilds the broadphase for fast queries; call it after adding many bodies at once, such as
    /// when a level loads.
    pub fn optimize_broadphase(&mut self) {
        self.raw.optimize_broadphase();
    }

    pub fn set_gravity(&mut self, gravity: Vec3) {
        self.raw.set_gravity(gravity.to_array());
    }

    /// The body's state; `None` when the handle names no body.
    pub fn body(&self, body: BodyHandle) -> Option<BodyState> {
        self.raw.body_state(body.0).map(|s| BodyState {
            position: DVec3::from_array(s.position),
            rotation: Quat::from_array(s.rotation),
            linear_velocity: Vec3::from_array(s.linear_velocity),
            angular_velocity: Vec3::from_array(s.angular_velocity),
            active: s.active,
        })
    }

    /// Teleports a body; it does not sweep through what lies between.
    pub fn set_transform(&mut self, body: BodyHandle, position: DVec3, rotation: Quat) {
        self.raw
            .set_transform(body.0, position.to_array(), rotation.to_array());
    }

    pub fn set_velocity(&mut self, body: BodyHandle, linear: Vec3, angular: Vec3) {
        self.raw
            .set_velocity(body.0, linear.to_array(), angular.to_array());
    }

    /// Changes a dynamic body's momentum at once (N·s) through its centre of mass, waking it.
    pub fn add_impulse(&mut self, body: BodyHandle, impulse: Vec3) {
        self.raw.add_impulse(body.0, impulse.to_array());
    }

    /// As [`PhysicsWorld::add_impulse`], applied at a world-space point: it also spins the body.
    pub fn add_impulse_at(&mut self, body: BodyHandle, impulse: Vec3, point: DVec3) {
        self.raw
            .add_impulse_at(body.0, impulse.to_array(), point.to_array());
    }

    /// Pushes a dynamic body (N) through its centre of mass during the next step only.
    pub fn add_force(&mut self, body: BodyHandle, force: Vec3) {
        self.raw.add_force(body.0, force.to_array());
    }

    /// Moves a kinematic body to a pose by the end of the next step of `dt`, giving it the
    /// velocity that takes it there so it pushes what it meets.
    pub fn move_kinematic(&mut self, body: BodyHandle, position: DVec3, rotation: Quat, dt: f32) {
        self.raw
            .move_kinematic(body.0, position.to_array(), rotation.to_array(), dt);
    }

    /// Wakes a sleeping body, or puts one to sleep.
    pub fn set_active(&mut self, body: BodyHandle, active: bool) {
        self.raw.set_active(body.0, active);
    }

    /// The closest body along `origin + direction * max_distance`; `direction` need not be unit
    /// length. `ignore` skips one body, such as the caster's own.
    pub fn cast_ray(
        &self,
        origin: DVec3,
        direction: Vec3,
        max_distance: f32,
        ignore: Option<BodyHandle>,
    ) -> Option<Hit> {
        let translation = direction.normalize_or_zero() * max_distance;
        self.raw
            .cast_ray(
                origin.to_array(),
                translation.to_array(),
                raw_ignore(ignore),
            )
            .map(Hit::from)
    }

    /// Sweeps `shape` from a pose along `translation`; the first body it touches. A shape that
    /// starts inside a body hits it at fraction 0 with its penetration.
    pub fn cast_shape(
        &self,
        shape: &Shape,
        position: DVec3,
        rotation: Quat,
        translation: Vec3,
        ignore: Option<BodyHandle>,
    ) -> Option<Hit> {
        self.raw
            .cast_shape(
                &shape.raw,
                position.to_array(),
                rotation.to_array(),
                translation.to_array(),
                raw_ignore(ignore),
            )
            .map(Hit::from)
    }

    /// Every body `shape` overlaps at a pose, each once, in handle order.
    pub fn overlap_shape(
        &self,
        shape: &Shape,
        position: DVec3,
        rotation: Quat,
        ignore: Option<BodyHandle>,
    ) -> Vec<BodyHandle> {
        self.raw
            .overlap_shape(
                &shape.raw,
                position.to_array(),
                rotation.to_array(),
                raw_ignore(ignore),
            )
            .into_iter()
            .map(BodyHandle)
            .collect()
    }

    /// Snapshots the simulation: positions, velocities, sleep and contacts, everything a step
    /// needs to repeat exactly. Restoring it and stepping the same inputs gives the same result.
    pub fn save_state(&mut self, scope: StateScope<'_>) -> PhysicsState {
        let bytes = match scope {
            StateScope::All => self.raw.save(None),
            StateScope::Bodies(list) => {
                let raw: Vec<u32> = list.iter().map(|b| b.0).collect();
                self.raw.save(Some(&raw))
            }
        };
        PhysicsState { bytes }
    }

    /// Rolls the bodies a snapshot holds back to it; the other bodies keep their state. Fails,
    /// changing nothing, when one of its bodies has been removed: removed bodies are not
    /// brought back.
    pub fn restore_state(&mut self, state: &PhysicsState) -> Result<(), RestoreError> {
        if self.raw.restore(&state.bytes) {
            Ok(())
        } else {
            Err(RestoreError)
        }
    }

    pub fn body_count(&self) -> u32 {
        self.raw.body_count()
    }

    /// Bodies awake and moving.
    pub fn active_count(&self) -> u32 {
        self.raw.active_count()
    }
}

fn raw_ignore(ignore: Option<BodyHandle>) -> u32 {
    ignore.map_or(jolt::INVALID_BODY, |b| b.0)
}
