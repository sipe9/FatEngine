//! fe_physics against answers worked out by hand: queries, motion, determinism and rollback.

use std::sync::Arc;

use fe_core::jobs::JobSystem;
use fe_math::glam::DVec3;
use fe_math::{Quat, Vec3};
use fe_physics::{
    BodyDesc, BodyHandle, BodyState, Hit, PhysicsSettings, PhysicsWorld, Shape, StateScope,
};

const DT: f32 = 1.0 / 60.0;

fn world() -> PhysicsWorld {
    PhysicsWorld::new(&PhysicsSettings::default(), None)
}

/// A static slab whose top face is at y = 0 under `centre`.
fn ground(world: &mut PhysicsWorld, centre: DVec3) -> BodyHandle {
    let slab = Shape::cuboid(Vec3::new(50.0, 0.5, 50.0));
    world
        .add_body(&BodyDesc::static_body(slab, centre - DVec3::Y * 0.5).with_user_data(7))
        .expect("room for the ground")
}

fn steps(world: &mut PhysicsWorld, n: usize) {
    for _ in 0..n {
        world.step(DT).expect("no overflow");
    }
}

fn near(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

#[test]
fn ray_hits_the_ground_where_expected() {
    let mut w = world();
    let g = ground(&mut w, DVec3::ZERO);
    let hit = w
        .cast_ray(DVec3::new(1.0, 10.0, -2.0), -Vec3::Y, 20.0, None)
        .expect("hit");
    assert_eq!(hit.body, g);
    assert_eq!(hit.user_data, 7);
    assert!(near(hit.fraction as f64, 0.5, 1e-5), "{hit:?}");
    assert!(
        near(hit.point.y, 0.0, 1e-4)
            && near(hit.point.x, 1.0, 1e-6)
            && near(hit.point.z, -2.0, 1e-6)
    );
    assert!(hit.normal.abs_diff_eq(Vec3::Y, 1e-4), "{hit:?}");
    assert_eq!(hit.penetration, 0.0);

    assert!(
        w.cast_ray(DVec3::new(1.0, 10.0, -2.0), -Vec3::Y, 9.0, None)
            .is_none(),
        "too short"
    );
    assert!(
        w.cast_ray(DVec3::new(1.0, 10.0, -2.0), Vec3::Y, 20.0, None)
            .is_none(),
        "away"
    );
    assert!(
        w.cast_ray(DVec3::new(1.0, 10.0, -2.0), -Vec3::Y, 20.0, Some(g))
            .is_none(),
        "ignored"
    );
}

#[test]
fn queries_stay_exact_100_km_out() {
    let far = DVec3::new(100_000.0, 0.0, -100_000.0);
    let mut w = world();
    ground(&mut w, far);
    let hit = w
        .cast_ray(far + DVec3::new(0.25, 3.0, 0.125), -Vec3::Y, 10.0, None)
        .expect("hit");
    // Double precision positions: the hit lands within a micrometre of where it should.
    assert!(
        near(hit.point.x, far.x + 0.25, 1e-6) && near(hit.point.z, far.z + 0.125, 1e-6),
        "{hit:?}"
    );
    assert!(near(hit.point.y, 0.0, 1e-4), "{hit:?}");

    let ball = Shape::sphere(0.5);
    let hit = w.cast_shape(
        &ball,
        far + DVec3::new(0.0, 5.0, 0.0),
        Quat::IDENTITY,
        -Vec3::Y * 10.0,
        None,
    );
    let hit = hit.expect("hit");
    assert!(near(hit.fraction as f64, 0.45, 1e-4), "{hit:?}");
    assert!(
        near(hit.point.x, far.x, 1e-4) && near(hit.point.y, 0.0, 1e-3),
        "{hit:?}"
    );
}

#[test]
fn shape_cast_touches_and_reports_penetration() {
    let mut w = world();
    let g = ground(&mut w, DVec3::ZERO);
    let ball = Shape::sphere(0.5);
    // The ball's bottom reaches y = 0 when its centre is at 0.5: 9.5 of the 20 metres.
    let hit = w
        .cast_shape(
            &ball,
            DVec3::new(0.0, 10.0, 0.0),
            Quat::IDENTITY,
            -Vec3::Y * 20.0,
            None,
        )
        .expect("hit");
    assert_eq!(hit.body, g);
    assert!(near(hit.fraction as f64, 9.5 / 20.0, 1e-4), "{hit:?}");
    assert!(near(hit.point.y, 0.0, 1e-3), "{hit:?}");
    assert!(hit.normal.abs_diff_eq(Vec3::Y, 1e-3), "{hit:?}");
    assert_eq!(hit.penetration, 0.0);

    // Starting 0.3 m deep: a hit at the start, with how deep it is.
    let hit = w
        .cast_shape(
            &ball,
            DVec3::new(0.0, 0.2, 0.0),
            Quat::IDENTITY,
            -Vec3::Y,
            None,
        )
        .expect("hit");
    assert_eq!(hit.fraction, 0.0);
    assert!(near(hit.penetration as f64, 0.3, 1e-3), "{hit:?}");
    assert!(hit.normal.abs_diff_eq(Vec3::Y, 1e-3), "{hit:?}");

    // A capsule lies along Y: 0.5 + 0.25 below its centre.
    let pill = Shape::capsule(0.5, 0.25);
    let hit = w
        .cast_shape(
            &pill,
            DVec3::new(0.0, 10.0, 0.0),
            Quat::IDENTITY,
            -Vec3::Y * 20.0,
            None,
        )
        .expect("hit");
    assert!(near(hit.fraction as f64, 9.25 / 20.0, 1e-4), "{hit:?}");
    // Laid on its side it is 0.25 tall.
    let side = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
    let hit = w
        .cast_shape(
            &pill,
            DVec3::new(0.0, 10.0, 0.0),
            side,
            -Vec3::Y * 20.0,
            None,
        )
        .expect("hit");
    assert!(near(hit.fraction as f64, 9.75 / 20.0, 1e-4), "{hit:?}");
}

#[test]
fn overlap_lists_each_body_once_in_order() {
    let mut w = world();
    let ball = Shape::sphere(0.5);
    let balls: Vec<BodyHandle> = (0..4)
        .map(|i| {
            w.add_body(&BodyDesc::static_body(
                ball.clone(),
                DVec3::new(i as f64 * 2.0, 0.0, 0.0),
            ))
            .unwrap()
        })
        .collect();
    // A box from x = -0.2 to 2.2 overlaps the first two.
    let probe = Shape::cuboid(Vec3::new(1.2, 0.2, 0.2));
    let found = w.overlap_shape(&probe, DVec3::new(1.0, 0.0, 0.0), Quat::IDENTITY, None);
    let mut expect = vec![balls[0], balls[1]];
    expect.sort();
    assert_eq!(found, expect);
    assert_eq!(
        w.overlap_shape(
            &probe,
            DVec3::new(1.0, 0.0, 0.0),
            Quat::IDENTITY,
            Some(balls[0])
        ),
        vec![balls[1]]
    );
    assert!(
        w.overlap_shape(&probe, DVec3::new(1.0, 5.0, 0.0), Quat::IDENTITY, None)
            .is_empty()
    );
    // Turned 90 degrees about Y it reaches along Z instead, and touches only the ball it sits on.
    let turned = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    assert_eq!(
        w.overlap_shape(&probe, DVec3::new(2.0, 0.0, 0.0), turned, None),
        vec![balls[1]]
    );
}

#[test]
fn convex_hull_collides_and_flat_input_is_refused() {
    let corners: Vec<Vec3> = (0..8)
        .map(|i| {
            Vec3::new(
                if i & 1 == 0 { -1.0 } else { 1.0 },
                if i & 2 == 0 { -0.5 } else { 0.5 },
                if i & 4 == 0 { -1.0 } else { 1.0 },
            )
        })
        .collect();
    let hull = Shape::convex_hull(&corners).expect("a box hull");
    let mut w = world();
    let body = w
        .add_body(&BodyDesc::static_body(hull, DVec3::new(0.0, 3.0, 0.0)))
        .unwrap();
    let hit = w
        .cast_ray(DVec3::new(0.3, 10.0, 0.3), -Vec3::Y, 10.0, None)
        .expect("hit");
    assert_eq!(hit.body, body);
    assert!(near(hit.point.y, 3.5, 1e-3), "{hit:?}");

    let flat = [Vec3::ZERO, Vec3::X, Vec3::Z, Vec3::new(1.0, 0.0, 1.0)];
    assert!(Shape::convex_hull(&flat).is_none());
    assert!(
        Shape::new(fe_physics::ShapeKind::Sphere { radius: 1.0 }, 0.0).is_none(),
        "zero density"
    );
}

#[test]
fn free_fall_follows_the_integrator() {
    let mut w = world();
    let mut desc = BodyDesc::dynamic(Shape::sphere(0.5), DVec3::new(0.0, 100.0, 0.0));
    desc.linear_damping = 0.0;
    let ball = w.add_body(&desc).unwrap();
    let n = 60;
    steps(&mut w, n);
    let s = w.body(ball).unwrap();
    let g = 9.81f64;
    let dt = DT as f64;
    // Symplectic Euler: velocity first, then position with the new velocity.
    let y = 100.0 - g * dt * dt * (n * (n + 1) / 2) as f64;
    assert!(near(s.linear_velocity.y as f64, -g, 1e-3), "{s:?}");
    assert!(near(s.position.y, y, 1e-3), "{s:?} against {y}");
    assert!(s.active);
}

#[test]
fn box_comes_to_rest_and_sleeps() {
    let mut w = world();
    ground(&mut w, DVec3::ZERO);
    let cube = w
        .add_body(
            &BodyDesc::dynamic(Shape::cuboid(Vec3::splat(0.5)), DVec3::new(0.0, 2.0, 0.0))
                .with_rotation(Quat::from_rotation_y(0.3)),
        )
        .unwrap();
    steps(&mut w, 60 * 5);
    let s = w.body(cube).unwrap();
    // Jolt lets resting contacts sink up to its penetration slop, 2 cm, to keep them steady.
    assert!(s.position.y > 0.48 && s.position.y <= 0.5 + 1e-4, "{s:?}");
    assert!(!s.active, "asleep after 5 s: {s:?}");
    assert_eq!(w.active_count(), 0);

    // An impulse wakes it.
    w.add_impulse(cube, Vec3::Y * 1000.0);
    assert!(w.body(cube).unwrap().active);
}

#[test]
fn impulse_changes_velocity_by_impulse_over_mass() {
    let mut w = world();
    let mut desc = BodyDesc::dynamic(Shape::sphere(0.5), DVec3::ZERO);
    desc.gravity_factor = 0.0;
    desc.linear_damping = 0.0;
    let ball = w.add_body(&desc).unwrap();
    let mass = 4.0 / 3.0 * std::f32::consts::PI * 0.125 * fe_physics::DEFAULT_DENSITY;
    w.add_impulse(ball, Vec3::X * mass * 2.0);
    w.step(DT).unwrap();
    let s = w.body(ball).unwrap();
    assert!(s.linear_velocity.abs_diff_eq(Vec3::X * 2.0, 1e-3), "{s:?}");
    assert!(near(s.position.x, 2.0 * DT as f64, 1e-5), "{s:?}");

    // Off centre it also spins.
    w.add_impulse_at(ball, Vec3::Z * mass, DVec3::new(0.5, 0.0, 0.0));
    assert!(w.body(ball).unwrap().angular_velocity.length() > 0.1);
}

#[test]
fn kinematic_body_reaches_its_target_and_pushes() {
    let mut w = world();
    ground(&mut w, DVec3::ZERO);
    let paddle = w
        .add_body(&BodyDesc::kinematic(
            Shape::cuboid(Vec3::new(0.1, 0.5, 1.0)),
            DVec3::new(0.0, 0.5, 0.0),
        ))
        .unwrap();
    let cube = w
        .add_body(&BodyDesc::dynamic(
            Shape::cuboid(Vec3::splat(0.25)),
            DVec3::new(0.6, 0.25, 0.0),
        ))
        .unwrap();
    for i in 1..=60 {
        let x = i as f64 * 0.02;
        w.move_kinematic(paddle, DVec3::new(x, 0.5, 0.0), Quat::IDENTITY, DT);
        w.step(DT).unwrap();
    }
    let p = w.body(paddle).unwrap();
    assert!(
        near(p.position.x, 1.2, 1e-5) && near(p.position.y, 0.5, 1e-6),
        "{p:?}"
    );
    let c = w.body(cube).unwrap();
    assert!(c.position.x > 1.3, "pushed ahead of the paddle: {c:?}");
}

#[test]
fn removed_bodies_are_gone() {
    let mut w = world();
    let g = ground(&mut w, DVec3::ZERO);
    assert_eq!(w.body_count(), 1);
    w.remove_body(g);
    assert_eq!(w.body_count(), 0);
    assert!(w.body(g).is_none());
    assert!(w.cast_ray(DVec3::Y, -Vec3::Y, 5.0, None).is_none());
    w.remove_body(g); // a second time is ignored
    assert_eq!(w.bodies().count(), 0);
    // A new body may reuse the slot; the old handle still names nothing.
    let again = ground(&mut w, DVec3::ZERO);
    assert_ne!(again, g);
    let listed: Vec<_> = w
        .bodies()
        .map(|(h, s, m)| (h, s.kind().clone(), m))
        .collect();
    assert_eq!(
        listed,
        vec![(
            again,
            fe_physics::ShapeKind::Cuboid {
                half_extents: Vec3::new(50.0, 0.5, 50.0)
            },
            fe_physics::Motion::Static
        )]
    );
    assert!(w.body(g).is_none());
}

/// A pile of boxes dropped on the ground, offset along X.
fn pile(w: &mut PhysicsWorld, x: f64, count: usize) -> Vec<BodyHandle> {
    let cube = Shape::cuboid(Vec3::splat(0.25));
    (0..count)
        .map(|i| {
            let (layer, cell) = (i / 16, i % 16);
            let pos = DVec3::new(
                x + (cell % 4) as f64 * 0.55 + (layer % 2) as f64 * 0.2,
                0.5 + layer as f64 * 0.6,
                (cell / 4) as f64 * 0.55,
            );
            let spin =
                Quat::from_rotation_y(i as f32 * 0.37) * Quat::from_rotation_x(i as f32 * 0.11);
            w.add_body(&BodyDesc::dynamic(cube.clone(), pos).with_rotation(spin))
                .unwrap()
        })
        .collect()
}

fn states(w: &PhysicsWorld, bodies: &[BodyHandle]) -> Vec<BodyState> {
    bodies.iter().map(|b| w.body(*b).unwrap()).collect()
}

/// Bit-exact comparison (`PartialEq` on floats would treat -0 and 0 as equal).
fn bits(states: &[BodyState]) -> Vec<u64> {
    states
        .iter()
        .flat_map(|s| {
            let f = s
                .rotation
                .to_array()
                .into_iter()
                .chain(s.linear_velocity.to_array())
                .chain(s.angular_velocity.to_array());
            s.position
                .to_array()
                .into_iter()
                .map(f64::to_bits)
                .chain(f.map(|v| v.to_bits() as u64))
        })
        .collect()
}

fn run_pile(jobs: Option<Arc<JobSystem>>) -> Vec<u64> {
    let mut w = PhysicsWorld::new(&PhysicsSettings::default(), jobs);
    ground(&mut w, DVec3::ZERO);
    let bodies = pile(&mut w, 0.0, 160);
    steps(&mut w, 120);
    bits(&states(&w, &bodies))
}

#[test]
fn same_result_whatever_the_worker_count() {
    let inline = run_pile(None);
    for workers in [1, 3, 7] {
        let jobs = Arc::new(JobSystem::new(workers));
        assert!(
            run_pile(Some(jobs.clone())) == inline,
            "{workers} workers differ from inline"
        );
        assert!(
            run_pile(Some(jobs)) == inline,
            "{workers} workers differ on a second run"
        );
    }
}

#[test]
fn full_rollback_repeats_exactly() {
    let mut w = PhysicsWorld::new(
        &PhysicsSettings::default(),
        Some(Arc::new(JobSystem::new(3))),
    );
    ground(&mut w, DVec3::ZERO);
    let bodies = pile(&mut w, 0.0, 96);
    steps(&mut w, 30);
    let saved = w.save_state(StateScope::All);
    let at_save = bits(&states(&w, &bodies));
    steps(&mut w, 60);
    let first = bits(&states(&w, &bodies));

    w.restore_state(&saved).unwrap();
    assert!(bits(&states(&w, &bodies)) == at_save);
    steps(&mut w, 60);
    assert!(
        bits(&states(&w, &bodies)) == first,
        "replay after rollback diverged"
    );
}

#[test]
fn scoped_rollback_leaves_other_bodies_alone() {
    let mut w = world();
    ground(&mut w, DVec3::ZERO);
    let a = pile(&mut w, -20.0, 48);
    let b = pile(&mut w, 20.0, 48);
    steps(&mut w, 30);
    let saved = w.save_state(StateScope::Bodies(&a));
    let a_at_save = bits(&states(&w, &a));
    steps(&mut w, 60);
    let a_first = bits(&states(&w, &a));
    let b_now = bits(&states(&w, &b));

    w.restore_state(&saved).unwrap();
    assert!(bits(&states(&w, &a)) == a_at_save, "A rolled back");
    assert!(bits(&states(&w, &b)) == b_now, "B untouched");
    steps(&mut w, 60);
    assert!(
        bits(&states(&w, &a)) == a_first,
        "A replays exactly while B is elsewhere in time"
    );

    // A snapshot holding a removed body is refused and changes nothing.
    let before = bits(&states(&w, &a[1..]));
    w.remove_body(a[0]);
    assert!(w.restore_state(&saved).is_err());
    assert!(bits(&states(&w, &a[1..])) == before);
    let full = w.save_state(StateScope::All);
    assert!(w.restore_state(&full).is_ok());
}

#[test]
fn queries_run_from_many_threads() {
    let mut w = world();
    ground(&mut w, DVec3::ZERO);
    let w = &w;
    std::thread::scope(|scope| {
        for t in 0..4 {
            scope.spawn(move || {
                for i in 0..1000 {
                    let x = (t * 1000 + i) as f64 * 0.01 - 20.0;
                    let hit: Hit = w
                        .cast_ray(DVec3::new(x, 5.0, 0.0), -Vec3::Y, 10.0, None)
                        .expect("hit");
                    assert!(near(hit.point.y, 0.0, 1e-4));
                }
            });
        }
    });
}
