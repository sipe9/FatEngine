//! The spike's C interface (csrc/spike.h), once per library, behind one Rust trait.

use std::ffi::c_void;

use fe_core::jobs::{JobHandle, JobSystem, Priority};

/// A body's state as the library reports it.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Body {
    pub pos: [f64; 3],
    pub rot: [f32; 4],
    pub lin: [f32; 3],
    pub ang: [f32; 3],
}

/// The closest hit of a ray.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct Hit {
    pub hit: i32,
    pub body: i32,
    pub fraction: f32,
    pub point: [f64; 3],
    pub normal: [f32; 3],
}

type TaskFn = unsafe extern "C" fn(*mut c_void);
type EnqueueFn = unsafe extern "C" fn(TaskFn, *mut c_void, *mut c_void) -> *mut c_void;
type FinishFn = unsafe extern "C" fn(*mut c_void, *mut c_void);

#[repr(C)]
struct Config {
    workers: i32,
    enqueue: Option<EnqueueFn>,
    finish: Option<FinishFn>,
    user: *mut c_void,
    max_bodies: i32,
    sub_steps: i32,
}

#[repr(C)]
struct World {
    _private: [u8; 0],
}

/// One physics library behind the spike interface.
pub trait Physics {
    /// Where its threads come from, for the report.
    fn threads(&self) -> &'static str;
    fn add_box(
        &mut self,
        dynamic: bool,
        pos: [f64; 3],
        rot: [f32; 4],
        half: [f32; 3],
        friction: f32,
        density: f32,
    ) -> usize;
    /// Called once after the scene is built (Jolt optimises its broadphase).
    fn optimize(&mut self);
    fn step(&mut self, dt: f32);
    fn body(&mut self, index: usize) -> Body;
    fn awake(&mut self) -> usize;
    fn raycast(&mut self, origin: [f64; 3], translation: [f32; 3]) -> Hit;
    fn save(&mut self) -> Vec<u8>;
    fn restore(&mut self, state: &[u8]) -> bool;
}

/// Runs a library's task on `fe_core::jobs`; `user` is the [`JobSystem`].
///
/// # Safety
/// `user` must point to a live `JobSystem`, and `task(context)` must be safe to call once on any
/// thread (the library's contract).
unsafe extern "C" fn enqueue(task: TaskFn, context: *mut c_void, user: *mut c_void) -> *mut c_void {
    // SAFETY: the caller passes the JobSystem the world was created with; it outlives the world.
    let jobs = unsafe { &*(user as *const JobSystem) };
    let context = context as usize;
    let handle = jobs.spawn(Priority::High, move || {
        // SAFETY: the library hands out each task once and keeps `context` alive until
        // finish() returns for it.
        unsafe { task(context as *mut c_void) }
    });
    Box::into_raw(Box::new(handle)).cast()
}

/// Waits for a task from [`enqueue`], running other jobs meanwhile.
///
/// # Safety
/// `task` must come from [`enqueue`] and be finished once; `user` as for [`enqueue`].
unsafe extern "C" fn finish(task: *mut c_void, user: *mut c_void) {
    // SAFETY: as in enqueue.
    let jobs = unsafe { &*(user as *const JobSystem) };
    // SAFETY: `task` is the Box made by enqueue, handed back exactly once.
    let handle = unsafe { Box::from_raw(task.cast::<JobHandle>()) };
    jobs.wait(&handle);
}

macro_rules! library {
    ($name:ident, $label:literal, $create:ident, $destroy:ident, $add_box:ident, $optimize:ident, $step:ident,
     $body:ident, $awake:ident, $raycast:ident, $save:ident, $restore:ident, $own_jobs:expr) => {
        #[cfg(fe_spike_vendor)]
        unsafe extern "C" {
            fn $create(config: *const Config) -> *mut World;
            fn $destroy(world: *mut World);
            fn $add_box(
                world: *mut World,
                dynamic: i32,
                pos: *const f64,
                rot: *const f32,
                half: *const f32,
                friction: f32,
                density: f32,
            ) -> i32;
            fn $optimize(world: *mut World);
            fn $step(world: *mut World, dt: f32);
            fn $body(world: *mut World, index: i32, out: *mut Body);
            fn $awake(world: *mut World) -> i32;
            fn $raycast(
                world: *mut World,
                origin: *const f64,
                translation: *const f32,
                out: *mut Hit,
            );
            fn $save(world: *mut World, data: *mut *const u8) -> usize;
            fn $restore(world: *mut World, data: *const u8, size: usize) -> i32;
        }

        #[doc = concat!($label, " behind the spike interface.")]
        #[derive(Debug)]
        pub struct $name {
            world: *mut World,
            // Declared after `world`, so it is dropped after the world in Drop.
            jobs: Option<Box<JobSystem>>,
        }

        #[cfg(fe_spike_vendor)]
        impl $name {
            pub const LABEL: &'static str = $label;

            /// A world whose physics may use `workers` threads, the caller's included.
            pub fn new(workers: usize, sub_steps: i32) -> Self {
                let jobs =
                    ($own_jobs && workers > 1).then(|| Box::new(JobSystem::new(workers - 1)));
                let user = jobs.as_deref().map_or(std::ptr::null_mut(), |j| {
                    (j as *const JobSystem).cast_mut().cast::<c_void>()
                });
                let config = Config {
                    workers: workers as i32,
                    enqueue: jobs.as_ref().map(|_| enqueue as EnqueueFn),
                    finish: jobs.as_ref().map(|_| finish as FinishFn),
                    user,
                    max_bodies: 65536,
                    sub_steps,
                };
                // SAFETY: config is valid for the call; the JobSystem it names lives in self.
                let world = unsafe { $create(&config) };
                assert!(!world.is_null(), "{} did not create a world", $label);
                $name { world, jobs }
            }
        }

        #[cfg(fe_spike_vendor)]
        impl Drop for $name {
            fn drop(&mut self) {
                // SAFETY: the world came from create and is destroyed once, before its jobs.
                unsafe { $destroy(self.world) };
                self.jobs.take();
            }
        }

        #[cfg(fe_spike_vendor)]
        impl Physics for $name {
            fn threads(&self) -> &'static str {
                if self.jobs.is_some() {
                    "fe_core::jobs"
                } else if $own_jobs {
                    "serial"
                } else {
                    "its own pool"
                }
            }
            fn add_box(
                &mut self,
                dynamic: bool,
                pos: [f64; 3],
                rot: [f32; 4],
                half: [f32; 3],
                friction: f32,
                density: f32,
            ) -> usize {
                // SAFETY: the arrays outlive the call; the world is live.
                let index = unsafe {
                    $add_box(
                        self.world,
                        dynamic as i32,
                        pos.as_ptr(),
                        rot.as_ptr(),
                        half.as_ptr(),
                        friction,
                        density,
                    )
                };
                index as usize
            }
            fn optimize(&mut self) {
                // SAFETY: the world is live.
                unsafe { $optimize(self.world) }
            }
            fn step(&mut self, dt: f32) {
                // SAFETY: the world is live; nothing else touches it during the step.
                unsafe { $step(self.world, dt) }
            }
            fn body(&mut self, index: usize) -> Body {
                let mut out = Body::default();
                // SAFETY: index came from add_box; out is a valid Body.
                unsafe { $body(self.world, index as i32, &mut out) };
                out
            }
            fn awake(&mut self) -> usize {
                // SAFETY: the world is live.
                unsafe { $awake(self.world) as usize }
            }
            fn raycast(&mut self, origin: [f64; 3], translation: [f32; 3]) -> Hit {
                let mut out = Hit::default();
                // SAFETY: the arrays outlive the call; out is a valid Hit.
                unsafe { $raycast(self.world, origin.as_ptr(), translation.as_ptr(), &mut out) };
                out
            }
            fn save(&mut self) -> Vec<u8> {
                let mut data = std::ptr::null();
                // SAFETY: the world owns the image until the next save; it is copied at once.
                unsafe {
                    let size = $save(self.world, &mut data);
                    std::slice::from_raw_parts(data, size).to_vec()
                }
            }
            fn restore(&mut self, state: &[u8]) -> bool {
                // SAFETY: state is a valid slice for the call.
                unsafe { $restore(self.world, state.as_ptr(), state.len()) != 0 }
            }
        }
    };
}

library!(
    Box3d,
    "Box3D",
    fe_b3_create,
    fe_b3_destroy,
    fe_b3_add_box,
    fe_b3_optimize,
    fe_b3_step,
    fe_b3_body,
    fe_b3_awake_count,
    fe_b3_raycast,
    fe_b3_save,
    fe_b3_restore,
    true
);
library!(
    Jolt,
    "Jolt",
    fe_jph_create,
    fe_jph_destroy,
    fe_jph_add_box,
    fe_jph_optimize,
    fe_jph_step,
    fe_jph_body,
    fe_jph_awake_count,
    fe_jph_raycast,
    fe_jph_save,
    fe_jph_restore,
    false
);
