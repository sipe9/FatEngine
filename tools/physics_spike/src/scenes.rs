//! The spike's scenes and measurements, run the same way on each library.

use std::time::Instant;

use serde_json::{Value, json};

use crate::ffi::{Body, Physics};

const DT: f32 = 1.0 / 60.0;
const FRICTION: f32 = 0.6;
const DENSITY: f32 = 1000.0;
const IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// The dynamic bodies of a scene, and where it was built.
struct Scene {
    dynamic: Vec<usize>,
    offset: [f64; 3],
}

fn at(o: [f64; 3], x: f64, y: f64, z: f64) -> [f64; 3] {
    [o[0] + x, o[1] + y, o[2] + z]
}

fn ground<P: Physics>(p: &mut P, o: [f64; 3]) {
    p.add_box(
        false,
        at(o, 0.0, -1.0, 0.0),
        IDENTITY,
        [100.0, 1.0, 100.0],
        FRICTION,
        DENSITY,
    );
}

/// A square pyramid of 1 m cubes, `n` on a side at the base (n = 14: 1,015 cubes).
fn pyramid<P: Physics>(p: &mut P, n: usize, o: [f64; 3]) -> Scene {
    ground(p, o);
    let mut dynamic = Vec::new();
    for layer in 0..n {
        let side = n - layer;
        let start = -(side as f64 - 1.0) * 0.5;
        for i in 0..side {
            for j in 0..side {
                let pos = at(o, start + i as f64, 0.5 + layer as f64, start + j as f64);
                dynamic.push(p.add_box(true, pos, IDENTITY, [0.5, 0.5, 0.5], FRICTION, DENSITY));
            }
        }
    }
    p.optimize();
    Scene { dynamic, offset: o }
}

/// 1,000 cubes (0.4 m half widths) in a 10 x 10 x 10 lattice, turned by a seeded random rotation,
/// dropped onto the ground into a pile.
fn rain<P: Physics>(p: &mut P, o: [f64; 3]) -> Scene {
    ground(p, o);
    let mut rng = 0x9E37_79B9_7F4A_7C15_u64;
    let mut dynamic = Vec::new();
    for k in 0..10 {
        for i in 0..10 {
            for j in 0..10 {
                let pos = at(
                    o,
                    -7.2 + 1.6 * i as f64,
                    4.0 + 1.6 * k as f64,
                    -7.2 + 1.6 * j as f64,
                );
                let axis = [
                    next(&mut rng) - 0.5,
                    next(&mut rng) - 0.5,
                    next(&mut rng) - 0.5,
                ];
                let rot = axis_angle(axis, 0.6 * next(&mut rng));
                dynamic.push(p.add_box(true, pos, rot, [0.4, 0.4, 0.4], FRICTION, DENSITY));
            }
        }
    }
    p.optimize();
    Scene { dynamic, offset: o }
}

/// xorshift64*, as a float in [0, 1).
fn next(state: &mut u64) -> f32 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 24) as f32
}

fn axis_angle(axis: [f32; 3], angle: f32) -> [f32; 4] {
    let len = (axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2])
        .sqrt()
        .max(1e-6);
    let s = (angle * 0.5).sin() / len;
    [axis[0] * s, axis[1] * s, axis[2] * s, (angle * 0.5).cos()]
}

/// FNV-1a over the exact bits of every dynamic body's state.
fn hash<P: Physics>(p: &mut P, scene: &Scene) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    let mut mix = |bits: u64| {
        h = (h ^ bits).wrapping_mul(0x0100_0000_01b3);
    };
    for &i in &scene.dynamic {
        let b = p.body(i);
        b.pos.iter().for_each(|v| mix(v.to_bits()));
        b.rot
            .iter()
            .chain(&b.lin)
            .chain(&b.ang)
            .for_each(|v| mix(u64::from(v.to_bits())));
    }
    h
}

fn bodies<P: Physics>(p: &mut P, scene: &Scene) -> Vec<Body> {
    scene.dynamic.iter().map(|&i| p.body(i)).collect()
}

/// Steps `steps` times and returns each step's time in milliseconds.
fn run<P: Physics>(p: &mut P, steps: usize) -> Vec<f64> {
    (0..steps)
        .map(|_| {
            let t = Instant::now();
            p.step(DT);
            t.elapsed().as_secs_f64() * 1e3
        })
        .collect()
}

fn mean(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

fn max(v: &[f64]) -> f64 {
    v.iter().copied().fold(0.0, f64::max)
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Everything the spike measures, for one library. `make(workers)` builds an empty world.
pub fn measure<P: Physics>(label: &str, make: &dyn Fn(usize) -> P, cores: usize) -> Value {
    println!("\n## {label}");
    let threads = make(cores.max(2)).threads();
    let mut out = serde_json::Map::new();
    out.insert("threads".into(), json!(threads));

    // Stacking and cost: a 1,015-cube pyramid for 10 s, on one thread and on all of them.
    for workers in [1, cores] {
        let mut p = make(workers);
        let scene = pyramid(&mut p, 14, [0.0; 3]);
        let start = bodies(&mut p, &scene);
        let times = run(&mut p, 600);
        let end = bodies(&mut p, &scene);
        let top = distance(
            start.last().expect("bodies").pos,
            end.last().expect("bodies").pos,
        );
        let worst = start
            .iter()
            .zip(&end)
            .map(|(a, b)| distance(a.pos, b.pos))
            .fold(0.0, f64::max);
        let awake = p.awake();
        println!(
            "pyramid 1015, {workers:>2} workers: {:.2} ms mean over the first 2 s, {:.2} ms mean, {:.2} ms max; \
             top cube moved {:.1} mm, worst {:.1} mm; {awake} awake after 10 s",
            mean(&times[..120]),
            mean(&times),
            max(&times),
            top * 1e3,
            worst * 1e3
        );
        out.insert(
            format!("pyramid_w{workers}"),
            json!({"mean_first_2s_ms": mean(&times[..120]), "mean_ms": mean(&times), "max_ms": max(&times),
                   "top_moved_mm": top * 1e3, "worst_moved_mm": worst * 1e3, "awake_after_10s": awake}),
        );
    }

    // A pile: 1,000 turned cubes falling together.
    for workers in [1, cores] {
        let mut p = make(workers);
        let scene = rain(&mut p, [0.0; 3]);
        let mut times = run(&mut p, 600);
        let awake10 = p.awake();
        times.extend(run(&mut p, 600));
        let awake20 = p.awake();
        let end = bodies(&mut p, &scene);
        run(&mut p, 1200);
        let awake40 = p.awake();
        let speed = |b: &Body| (b.lin[0].powi(2) + b.lin[1].powi(2) + b.lin[2].powi(2)).sqrt();
        let spin = |b: &Body| (b.ang[0].powi(2) + b.ang[1].powi(2) + b.ang[2].powi(2)).sqrt();
        let fastest = end.iter().map(speed).fold(0.0, f32::max);
        let spinning = end.iter().map(spin).fold(0.0, f32::max);
        let moving = end
            .iter()
            .filter(|b| speed(b) > 0.01 || spin(b) > 0.05)
            .count();
        let lowest = end.iter().map(|b| b.pos[1]).fold(f64::MAX, f64::min);
        let spread = end
            .iter()
            .map(|b| b.pos[0].abs().max(b.pos[2].abs()))
            .fold(0.0, f64::max);
        println!(
            "pile 1000,    {workers:>2} workers: {:.2} ms mean over the first 5 s, {:.2} ms max; awake {awake10} after 10 s, \
             {awake20} after 20 s; at 20 s {moving} faster than 1 cm/s or 0.05 rad/s, fastest {:.3} m/s, {:.3} rad/s, \
             lowest centre {lowest:.3} m, furthest {spread:.1} m out; {awake40} awake after 40 s",
            mean(&times[..300]),
            max(&times),
            fastest,
            spinning
        );
        out.insert(
            format!("pile_w{workers}"),
            json!({"mean_first_5s_ms": mean(&times[..300]), "max_ms": max(&times), "awake_after_10s": awake10,
                   "awake_after_20s": awake20, "moving_at_20s": moving, "fastest_m_s": fastest,
                   "fastest_rad_s": spinning, "lowest_centre_m": lowest, "furthest_m": spread, "awake_after_40s": awake40}),
        );
    }

    // Repeatability: the pile after 300 steps, twice per worker count.
    let mut hashes = Vec::new();
    for workers in [1, 2, 4, cores] {
        for _ in 0..2 {
            let mut p = make(workers);
            let scene = rain(&mut p, [0.0; 3]);
            run(&mut p, 300);
            hashes.push((workers, hash(&mut p, &scene)));
        }
    }
    let same = hashes.iter().all(|h| h.1 == hashes[0].1);
    println!(
        "repeatable:   {} ({})",
        if same {
            "yes, every run and worker count"
        } else {
            "NO"
        },
        hashes
            .iter()
            .map(|(w, h)| format!("{w}w {h:016x}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    out.insert(
        "repeatable".into(),
        json!({"same": same, "hashes": hashes.iter().map(|(w, h)| json!({"workers": w, "hash": format!("{h:016x}")})).collect::<Vec<_>>()}),
    );

    // Save and restore (N9): save mid-fall, run on, restore, run the same steps again.
    {
        let mut p = make(cores);
        let scene = rain(&mut p, [0.0; 3]);
        run(&mut p, 120);
        let at_save = hash(&mut p, &scene);
        let t = Instant::now();
        let state = p.save();
        let save_ms = t.elapsed().as_secs_f64() * 1e3;
        run(&mut p, 120);
        let first = hash(&mut p, &scene);
        let t = Instant::now();
        let restored = p.restore(&state);
        let restore_ms = t.elapsed().as_secs_f64() * 1e3;
        let back = hash(&mut p, &scene);
        run(&mut p, 120);
        let second = hash(&mut p, &scene);
        let exact = restored && back == at_save && second == first;
        println!(
            "save/restore: {} (restored {restored}, state back {}, re-run same {}); {} KiB, save {save_ms:.2} ms, \
             restore {restore_ms:.2} ms",
            if exact { "exact" } else { "NOT exact" },
            back == at_save,
            second == first,
            state.len() / 1024
        );
        out.insert(
            "save_restore".into(),
            json!({"exact": exact, "restored": restored, "state_back": back == at_save, "rerun_same": second == first,
                   "bytes": state.len(), "save_ms": save_ms, "restore_ms": restore_ms}),
        );
    }

    // The cost of a whole-world snapshot: the same pile with 20,000 static boxes elsewhere in the
    // world, as a streamed level would have.
    {
        let mut p = make(cores);
        let scene = rain(&mut p, [0.0; 3]);
        for i in 0..200 {
            for j in 0..100 {
                let pos = [150.0 + 2.0 * i as f64, 0.5, -100.0 + 2.0 * j as f64];
                p.add_box(false, pos, IDENTITY, [0.5, 0.5, 0.5], FRICTION, DENSITY);
            }
        }
        p.optimize();
        run(&mut p, 120);
        let t = Instant::now();
        let state = p.save();
        let save_ms = t.elapsed().as_secs_f64() * 1e3;
        run(&mut p, 60);
        let first = hash(&mut p, &scene);
        let t = Instant::now();
        let restored = p.restore(&state);
        let restore_ms = t.elapsed().as_secs_f64() * 1e3;
        run(&mut p, 60);
        let exact = restored && hash(&mut p, &scene) == first;
        println!(
            "+20k statics: save/restore {}; {} KiB, save {save_ms:.2} ms, restore {restore_ms:.2} ms",
            if exact { "exact" } else { "NOT exact" },
            state.len() / 1024
        );
        out.insert(
            "save_restore_20k_static".into(),
            json!({"exact": exact, "bytes": state.len(), "save_ms": save_ms, "restore_ms": restore_ms}),
        );
    }

    // Far from the origin: the pyramid 10 km and 100 km out, against the pyramid at the origin.
    // (A pile is chaotic: rounding differences grow into metres, so it would measure chaos.)
    {
        let mut p = make(cores);
        let scene = pyramid(&mut p, 14, [0.0; 3]);
        run(&mut p, 300);
        let near = bodies(&mut p, &scene);
        for km in [10.0, 100.0] {
            let o = [km * 1000.0, 0.0, km * 1000.0];
            let mut p = make(cores);
            let scene = pyramid(&mut p, 14, o);
            run(&mut p, 300);
            let far = bodies(&mut p, &scene);
            let worst = near
                .iter()
                .zip(&far)
                .map(|(a, b)| {
                    distance(
                        a.pos,
                        at(b.pos, -scene.offset[0], -scene.offset[1], -scene.offset[2]),
                    )
                })
                .fold(0.0, f64::max);
            let lowest = far
                .iter()
                .map(|b| b.pos[1] - scene.offset[1])
                .fold(f64::MAX, f64::min);
            println!(
                "{km:>5} km out:  pyramid cubes end at most {:.3} mm from where they end at the origin; lowest centre {:.4} m",
                worst * 1e3,
                lowest
            );
            out.insert(
                format!("far_{km}km"),
                json!({"worst_vs_origin_mm": worst * 1e3, "lowest_centre_m": lowest}),
            );
        }
    }

    // Raycasts: 10,000 rays down onto the settled pile, and exact hits on the ground near and far.
    for km in [0.0, 10.0] {
        let o = [km * 1000.0, 0.0, km * 1000.0];
        let mut p = make(cores);
        rain(&mut p, o);
        run(&mut p, 600);
        let t = Instant::now();
        let mut hits = 0;
        for i in 0..100 {
            for j in 0..100 {
                let origin = at(o, -12.0 + 0.24 * i as f64, 40.0, -12.0 + 0.24 * j as f64);
                hits += p.raycast(origin, [0.0, -60.0, 0.0]).hit;
            }
        }
        let per_ray_us = t.elapsed().as_secs_f64() * 1e6 / 10_000.0;
        let ground = p.raycast(at(o, 60.0, 10.0, 60.0), [0.0, -20.0, 0.0]);
        let error = ground.point[1] - o[1];
        println!(
            "rays {km:>4} km:  {hits} of 10000 hit, {per_ray_us:.2} us each; ground hit {} at y {error:+.6} m, normal y {:.4}",
            if ground.hit != 0 { "found" } else { "MISSED" },
            ground.normal[1]
        );
        out.insert(
            format!("rays_{km}km"),
            json!({"hits": hits, "us_per_ray": per_ray_us, "ground_hit": ground.hit != 0, "ground_y_error_m": error,
                   "ground_normal_y": ground.normal[1]}),
        );
    }
    Value::Object(out)
}
