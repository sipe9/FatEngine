//! Jolt Physics (D-011) behind our C layer (`csrc/fe_jolt.h`), with a thin safe wrapper.
//!
//! This crate is the backend of `fe_physics` and is used only by it: game and engine code use
//! `fe_physics`. Types here are plain arrays and raw body ids; `fe_physics` gives them meaning.
//! Jolt's jobs run on `fe_core::jobs` when a world is given a job system.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;

use fe_core::jobs::{JobSystem, Priority};

/// The id no body has.
pub const INVALID_BODY: u32 = u32::MAX;

mod sys {
    use std::ffi::c_void;

    #[repr(C)]
    pub struct FeJoltWorld {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct FeJoltShape {
        _private: [u8; 0],
    }

    pub type EnqueueFn =
        unsafe extern "C" fn(user: *mut c_void, system: *mut c_void, job: *mut c_void);

    #[repr(C)]
    pub struct WorldDesc {
        pub max_bodies: u32,
        pub max_body_pairs: u32,
        pub max_contact_constraints: u32,
        pub temp_allocator_bytes: u32,
        pub gravity: [f32; 3],
        pub enqueue: Option<EnqueueFn>,
        pub user: *mut c_void,
        pub max_concurrency: u32,
    }

    #[repr(C)]
    pub struct BodyDesc {
        pub shape: *const FeJoltShape,
        pub position: [f64; 3],
        pub rotation: [f32; 4],
        pub linear_velocity: [f32; 3],
        pub angular_velocity: [f32; 3],
        pub motion: u32,
        pub friction: f32,
        pub restitution: f32,
        pub linear_damping: f32,
        pub angular_damping: f32,
        pub gravity_factor: f32,
        pub allow_sleeping: u32,
        pub continuous: u32,
        pub activate: u32,
        pub user_data: u64,
    }

    #[repr(C)]
    #[derive(Debug, Default)]
    pub struct BodyState {
        pub position: [f64; 3],
        pub rotation: [f32; 4],
        pub linear_velocity: [f32; 3],
        pub angular_velocity: [f32; 3],
        pub active: u32,
    }

    #[repr(C)]
    #[derive(Debug, Default)]
    pub struct Hit {
        pub body: u32,
        pub fraction: f32,
        pub point: [f64; 3],
        pub normal: [f32; 3],
        pub penetration: f32,
        pub user_data: u64,
    }

    unsafe extern "C" {
        pub fn fe_jolt_shape_box(
            half: *const f32,
            convex_radius: f32,
            density: f32,
        ) -> *mut FeJoltShape;
        pub fn fe_jolt_shape_sphere(radius: f32, density: f32) -> *mut FeJoltShape;
        pub fn fe_jolt_shape_capsule(
            half_height: f32,
            radius: f32,
            density: f32,
        ) -> *mut FeJoltShape;
        pub fn fe_jolt_shape_convex_hull(
            points: *const f32,
            count: u32,
            convex_radius: f32,
            density: f32,
        ) -> *mut FeJoltShape;
        pub fn fe_jolt_shape_add_ref(shape: *const FeJoltShape) -> *mut FeJoltShape;
        pub fn fe_jolt_shape_release(shape: *const FeJoltShape);

        pub fn fe_jolt_world_create(desc: *const WorldDesc) -> *mut FeJoltWorld;
        pub fn fe_jolt_world_destroy(world: *mut FeJoltWorld);
        pub fn fe_jolt_world_step(world: *mut FeJoltWorld, dt: f32, collision_steps: i32) -> u32;
        pub fn fe_jolt_world_optimize(world: *mut FeJoltWorld);
        pub fn fe_jolt_world_set_gravity(world: *mut FeJoltWorld, gravity: *const f32);
        pub fn fe_jolt_world_body_count(world: *const FeJoltWorld) -> u32;
        pub fn fe_jolt_world_active_count(world: *const FeJoltWorld) -> u32;

        pub fn fe_jolt_body_create(world: *mut FeJoltWorld, desc: *const BodyDesc) -> u32;
        pub fn fe_jolt_body_destroy(world: *mut FeJoltWorld, body: u32);
        pub fn fe_jolt_body_state(world: *const FeJoltWorld, body: u32, out: *mut BodyState)
        -> i32;
        pub fn fe_jolt_body_set_transform(
            world: *mut FeJoltWorld,
            body: u32,
            position: *const f64,
            rotation: *const f32,
        );
        pub fn fe_jolt_body_set_velocity(
            world: *mut FeJoltWorld,
            body: u32,
            linear: *const f32,
            angular: *const f32,
        );
        pub fn fe_jolt_body_add_impulse(world: *mut FeJoltWorld, body: u32, impulse: *const f32);
        pub fn fe_jolt_body_add_impulse_at(
            world: *mut FeJoltWorld,
            body: u32,
            impulse: *const f32,
            point: *const f64,
        );
        pub fn fe_jolt_body_add_force(world: *mut FeJoltWorld, body: u32, force: *const f32);
        pub fn fe_jolt_body_move_kinematic(
            world: *mut FeJoltWorld,
            body: u32,
            position: *const f64,
            rotation: *const f32,
            dt: f32,
        );
        pub fn fe_jolt_body_set_active(world: *mut FeJoltWorld, body: u32, active: i32);

        pub fn fe_jolt_cast_ray(
            world: *const FeJoltWorld,
            origin: *const f64,
            translation: *const f32,
            ignore: u32,
            out: *mut Hit,
        ) -> i32;
        pub fn fe_jolt_cast_shape(
            world: *const FeJoltWorld,
            shape: *const FeJoltShape,
            position: *const f64,
            rotation: *const f32,
            translation: *const f32,
            ignore: u32,
            out: *mut Hit,
        ) -> i32;
        pub fn fe_jolt_overlap_shape(
            world: *const FeJoltWorld,
            shape: *const FeJoltShape,
            position: *const f64,
            rotation: *const f32,
            ignore: u32,
            out: *mut u32,
            capacity: u32,
        ) -> u32;

        pub fn fe_jolt_save(
            world: *mut FeJoltWorld,
            bodies: *const u32,
            count: usize,
            data: *mut *const u8,
        ) -> usize;
        pub fn fe_jolt_restore(world: *mut FeJoltWorld, data: *const u8, size: usize) -> i32;

        pub fn fe_jolt_run_job(system: *mut c_void, job: *mut c_void);
    }
}

/// A collision shape. Immutable and reference counted: clones share one Jolt shape.
pub struct Shape(NonNull<sys::FeJoltShape>);

// SAFETY: Jolt shapes are immutable after creation and their reference count is atomic.
unsafe impl Send for Shape {}
// SAFETY: as above.
unsafe impl Sync for Shape {}

impl Shape {
    fn from_raw(raw: *mut sys::FeJoltShape) -> Option<Shape> {
        NonNull::new(raw).map(Shape)
    }

    /// A box; `convex_radius` rounds its edges (clamped to the smallest half extent).
    pub fn cuboid(half_extents: [f32; 3], convex_radius: f32, density: f32) -> Option<Shape> {
        // SAFETY: the array outlives the call.
        Shape::from_raw(unsafe {
            sys::fe_jolt_shape_box(half_extents.as_ptr(), convex_radius, density)
        })
    }

    pub fn sphere(radius: f32, density: f32) -> Option<Shape> {
        // SAFETY: plain values.
        Shape::from_raw(unsafe { sys::fe_jolt_shape_sphere(radius, density) })
    }

    /// A capsule along Y: a cylinder of `half_height` with hemispheres of `radius` on its ends.
    pub fn capsule(half_height: f32, radius: f32, density: f32) -> Option<Shape> {
        // SAFETY: plain values.
        Shape::from_raw(unsafe { sys::fe_jolt_shape_capsule(half_height, radius, density) })
    }

    /// The convex hull of `points`; `None` when they span no volume.
    pub fn convex_hull(points: &[[f32; 3]], convex_radius: f32, density: f32) -> Option<Shape> {
        // SAFETY: `points` is `points.len()` contiguous triples for the call.
        Shape::from_raw(unsafe {
            sys::fe_jolt_shape_convex_hull(
                points.as_ptr().cast(),
                points.len() as u32,
                convex_radius,
                density,
            )
        })
    }
}

impl Clone for Shape {
    fn clone(&self) -> Shape {
        // SAFETY: self holds a reference, so the shape is alive; add_ref returns the same shape.
        Shape(unsafe { NonNull::new_unchecked(sys::fe_jolt_shape_add_ref(self.0.as_ptr())) })
    }
}

impl Drop for Shape {
    fn drop(&mut self) {
        // SAFETY: releases the reference this handle holds, once.
        unsafe { sys::fe_jolt_shape_release(self.0.as_ptr()) }
    }
}

impl std::fmt::Debug for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Shape").field(&self.0).finish()
    }
}

/// How large a world may grow, and its gravity.
#[derive(Debug, Clone)]
pub struct WorldDesc {
    pub max_bodies: u32,
    pub max_body_pairs: u32,
    pub max_contact_constraints: u32,
    /// Per-step scratch memory; beyond it Jolt falls back to the heap.
    pub temp_allocator_bytes: u32,
    pub gravity: [f32; 3],
}

/// How a body moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    Static,
    Kinematic,
    Dynamic,
}

/// A body to create.
#[derive(Debug, Clone)]
pub struct BodyDesc<'a> {
    pub shape: &'a Shape,
    pub position: [f64; 3],
    pub rotation: [f32; 4],
    pub linear_velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub motion: Motion,
    pub friction: f32,
    pub restitution: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub gravity_factor: f32,
    pub allow_sleeping: bool,
    pub continuous: bool,
    pub activate: bool,
    pub user_data: u64,
}

/// A body's simulated state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyState {
    pub position: [f64; 3],
    pub rotation: [f32; 4],
    pub linear_velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub active: bool,
}

/// The closest hit of a ray or a shape cast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub body: u32,
    pub fraction: f32,
    pub point: [f64; 3],
    pub normal: [f32; 3],
    pub penetration: f32,
    pub user_data: u64,
}

impl From<sys::Hit> for Hit {
    fn from(h: sys::Hit) -> Hit {
        Hit {
            body: h.body,
            fraction: h.fraction,
            point: h.point,
            normal: h.normal,
            penetration: h.penetration,
            user_data: h.user_data,
        }
    }
}

/// Runs one Jolt job on `fe_core::jobs`; `user` is the world's [`JobSystem`].
///
/// # Safety
/// `user` must point to a live `JobSystem`; `system` and `job` are Jolt's, handed back once.
unsafe extern "C" fn enqueue(user: *mut c_void, system: *mut c_void, job: *mut c_void) {
    // SAFETY: the world keeps its JobSystem alive until after the C++ world (and its job system,
    // which waits for jobs in flight) is destroyed.
    let jobs = unsafe { &*(user as *const JobSystem) };
    let (system, job) = (system as usize, job as usize);
    drop(jobs.spawn(Priority::High, move || {
        // SAFETY: Jolt hands each job out once; it stays alive until run_job releases it.
        unsafe { sys::fe_jolt_run_job(system as *mut c_void, job as *mut c_void) }
    }));
}

/// A Jolt physics system.
///
/// Methods that take `&self` only read (state, queries) and may run on several threads at once;
/// anything that changes the world takes `&mut self`. That is what makes the C layer's use of
/// Jolt's non-locking interfaces sound.
pub struct World {
    raw: NonNull<sys::FeJoltWorld>,
    // Dropped after `raw` is destroyed (see Drop).
    _jobs: Option<Arc<JobSystem>>,
}

// SAFETY: the world is a heap object owned by this handle; Jolt does not tie it to a thread.
unsafe impl Send for World {}
// SAFETY: `&self` methods only read, through Jolt's queries and body locks, which are safe to run
// concurrently while nothing writes; writes need `&mut self`.
unsafe impl Sync for World {}

impl World {
    /// A world whose jobs run on `jobs`, or on the stepping thread with `None`.
    pub fn new(desc: &WorldDesc, jobs: Option<Arc<JobSystem>>) -> World {
        let raw_desc = sys::WorldDesc {
            max_bodies: desc.max_bodies,
            max_body_pairs: desc.max_body_pairs,
            max_contact_constraints: desc.max_contact_constraints,
            temp_allocator_bytes: desc.temp_allocator_bytes,
            gravity: desc.gravity,
            enqueue: jobs.as_ref().map(|_| enqueue as sys::EnqueueFn),
            user: jobs
                .as_ref()
                .map_or(std::ptr::null_mut(), |j| Arc::as_ptr(j).cast_mut().cast()),
            max_concurrency: jobs.as_ref().map_or(1, |j| j.worker_count() as u32 + 1),
        };
        // SAFETY: the desc is valid for the call; the JobSystem it names lives in the World.
        let raw = unsafe { sys::fe_jolt_world_create(&raw_desc) };
        World {
            raw: NonNull::new(raw).expect("fe_jolt_world_create returned null"),
            _jobs: jobs,
        }
    }

    fn ptr(&self) -> *mut sys::FeJoltWorld {
        self.raw.as_ptr()
    }

    /// Advances the simulation; returns Jolt's overflow bits (1 manifold cache, 2 body pairs,
    /// 4 contact constraints), 0 when nothing overflowed.
    pub fn step(&mut self, dt: f32, collision_steps: u32) -> u32 {
        // SAFETY: &mut self: nothing else touches the world during the step.
        unsafe { sys::fe_jolt_world_step(self.ptr(), dt, collision_steps.max(1) as i32) }
    }

    /// Rebuilds the broadphase after many bodies were added at once.
    pub fn optimize_broadphase(&mut self) {
        // SAFETY: &mut self.
        unsafe { sys::fe_jolt_world_optimize(self.ptr()) }
    }

    pub fn set_gravity(&mut self, gravity: [f32; 3]) {
        // SAFETY: &mut self; the array outlives the call.
        unsafe { sys::fe_jolt_world_set_gravity(self.ptr(), gravity.as_ptr()) }
    }

    pub fn body_count(&self) -> u32 {
        // SAFETY: a read.
        unsafe { sys::fe_jolt_world_body_count(self.ptr()) }
    }

    pub fn active_count(&self) -> u32 {
        // SAFETY: a read.
        unsafe { sys::fe_jolt_world_active_count(self.ptr()) }
    }

    /// Creates and adds a body; `None` when the world is full.
    pub fn create_body(&mut self, desc: &BodyDesc<'_>) -> Option<u32> {
        let raw = sys::BodyDesc {
            shape: desc.shape.0.as_ptr(),
            position: desc.position,
            rotation: desc.rotation,
            linear_velocity: desc.linear_velocity,
            angular_velocity: desc.angular_velocity,
            motion: match desc.motion {
                Motion::Static => 0,
                Motion::Kinematic => 1,
                Motion::Dynamic => 2,
            },
            friction: desc.friction,
            restitution: desc.restitution,
            linear_damping: desc.linear_damping,
            angular_damping: desc.angular_damping,
            gravity_factor: desc.gravity_factor,
            allow_sleeping: desc.allow_sleeping as u32,
            continuous: desc.continuous as u32,
            activate: desc.activate as u32,
            user_data: desc.user_data,
        };
        // SAFETY: &mut self; the desc and its shape are valid for the call (Jolt takes its own
        // reference to the shape).
        let id = unsafe { sys::fe_jolt_body_create(self.ptr(), &raw) };
        (id != INVALID_BODY).then_some(id)
    }

    /// Removes and destroys a body; an id that names no body is ignored.
    pub fn destroy_body(&mut self, body: u32) {
        // SAFETY: &mut self; the C layer checks the id.
        unsafe { sys::fe_jolt_body_destroy(self.ptr(), body) }
    }

    pub fn body_state(&self, body: u32) -> Option<BodyState> {
        let mut out = sys::BodyState::default();
        // SAFETY: a read under Jolt's body lock (which checks the id); out is valid.
        let found = unsafe { sys::fe_jolt_body_state(self.ptr(), body, &mut out) } != 0;
        found.then_some(BodyState {
            position: out.position,
            rotation: out.rotation,
            linear_velocity: out.linear_velocity,
            angular_velocity: out.angular_velocity,
            active: out.active != 0,
        })
    }

    pub fn set_transform(&mut self, body: u32, position: [f64; 3], rotation: [f32; 4]) {
        // SAFETY: &mut self; arrays outlive the call; Jolt checks the id.
        unsafe {
            sys::fe_jolt_body_set_transform(self.ptr(), body, position.as_ptr(), rotation.as_ptr())
        }
    }

    pub fn set_velocity(&mut self, body: u32, linear: [f32; 3], angular: [f32; 3]) {
        // SAFETY: as set_transform.
        unsafe {
            sys::fe_jolt_body_set_velocity(self.ptr(), body, linear.as_ptr(), angular.as_ptr())
        }
    }

    pub fn add_impulse(&mut self, body: u32, impulse: [f32; 3]) {
        // SAFETY: as set_transform.
        unsafe { sys::fe_jolt_body_add_impulse(self.ptr(), body, impulse.as_ptr()) }
    }

    pub fn add_impulse_at(&mut self, body: u32, impulse: [f32; 3], point: [f64; 3]) {
        // SAFETY: as set_transform.
        unsafe {
            sys::fe_jolt_body_add_impulse_at(self.ptr(), body, impulse.as_ptr(), point.as_ptr())
        }
    }

    pub fn add_force(&mut self, body: u32, force: [f32; 3]) {
        // SAFETY: as set_transform.
        unsafe { sys::fe_jolt_body_add_force(self.ptr(), body, force.as_ptr()) }
    }

    pub fn move_kinematic(&mut self, body: u32, position: [f64; 3], rotation: [f32; 4], dt: f32) {
        // SAFETY: as set_transform.
        unsafe {
            sys::fe_jolt_body_move_kinematic(
                self.ptr(),
                body,
                position.as_ptr(),
                rotation.as_ptr(),
                dt,
            )
        }
    }

    pub fn set_active(&mut self, body: u32, active: bool) {
        // SAFETY: as set_transform.
        unsafe { sys::fe_jolt_body_set_active(self.ptr(), body, active as i32) }
    }

    pub fn cast_ray(&self, origin: [f64; 3], translation: [f32; 3], ignore: u32) -> Option<Hit> {
        let mut out = sys::Hit::default();
        // SAFETY: a read; arrays and out are valid for the call.
        let hit = unsafe {
            sys::fe_jolt_cast_ray(
                self.ptr(),
                origin.as_ptr(),
                translation.as_ptr(),
                ignore,
                &mut out,
            )
        };
        (hit != 0).then(|| out.into())
    }

    pub fn cast_shape(
        &self,
        shape: &Shape,
        position: [f64; 3],
        rotation: [f32; 4],
        translation: [f32; 3],
        ignore: u32,
    ) -> Option<Hit> {
        let mut out = sys::Hit::default();
        // SAFETY: a read; the shape, arrays and out are valid for the call.
        let hit = unsafe {
            sys::fe_jolt_cast_shape(
                self.ptr(),
                shape.0.as_ptr(),
                position.as_ptr(),
                rotation.as_ptr(),
                translation.as_ptr(),
                ignore,
                &mut out,
            )
        };
        (hit != 0).then(|| out.into())
    }

    /// The bodies overlapping `shape` at the pose, each once, sorted by id.
    pub fn overlap_shape(
        &self,
        shape: &Shape,
        position: [f64; 3],
        rotation: [f32; 4],
        ignore: u32,
    ) -> Vec<u32> {
        let mut out = vec![0u32; 64];
        loop {
            // SAFETY: a read; `out` has `out.len()` slots for the call.
            let found = unsafe {
                sys::fe_jolt_overlap_shape(
                    self.ptr(),
                    shape.0.as_ptr(),
                    position.as_ptr(),
                    rotation.as_ptr(),
                    ignore,
                    out.as_mut_ptr(),
                    out.len() as u32,
                )
            } as usize;
            if found <= out.len() {
                out.truncate(found);
                return out;
            }
            out.resize(found, 0);
        }
    }

    /// Saves the simulation state: everything, or `bodies` and the contacts touching them.
    pub fn save(&mut self, bodies: Option<&[u32]>) -> Vec<u8> {
        let (ptr, len) = bodies.map_or((std::ptr::null(), 0), |b| (b.as_ptr(), b.len()));
        let mut data = std::ptr::null();
        // SAFETY: &mut self; the world owns the bytes until the next save, and they are copied now.
        unsafe {
            let size = sys::fe_jolt_save(self.ptr(), ptr, len, &mut data);
            std::slice::from_raw_parts(data, size).to_vec()
        }
    }

    /// Restores a [`World::save`]: the bodies it holds go back to their saved state. False, and
    /// nothing changes, when one of them no longer exists.
    pub fn restore(&mut self, state: &[u8]) -> bool {
        // SAFETY: &mut self; the slice is valid for the call, and the C layer checks its header.
        unsafe { sys::fe_jolt_restore(self.ptr(), state.as_ptr(), state.len()) != 0 }
    }
}

impl Drop for World {
    fn drop(&mut self) {
        // SAFETY: the world came from create and is destroyed once. Its job system waits for jobs
        // in flight, so the JobSystem (dropped after this) is no longer referenced.
        unsafe { sys::fe_jolt_world_destroy(self.ptr()) }
    }
}

impl std::fmt::Debug for World {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("World")
            .field("bodies", &self.body_count())
            .finish()
    }
}
