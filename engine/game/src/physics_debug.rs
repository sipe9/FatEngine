//! Physics as debug lines: every body's shape outlined where it is, coloured by how it moves.

use fe_math::{Affine3A, Vec3};
use fe_physics::{BodyHandle, Motion, PhysicsWorld, ShapeKind};
use fe_render::debug::DebugDraw;

/// Static bodies.
pub const STATIC_COLOR: [f32; 3] = [0.55, 0.57, 0.6];
/// Kinematic bodies.
pub const KINEMATIC_COLOR: [f32; 3] = [0.95, 0.6, 0.15];
/// Dynamic bodies, awake and asleep.
pub const AWAKE_COLOR: [f32; 3] = [0.3, 0.9, 0.4];
pub const ASLEEP_COLOR: [f32; 3] = [0.35, 0.5, 0.8];
/// Velocity arrows.
pub const VELOCITY_COLOR: [f32; 3] = [0.95, 0.85, 0.2];

/// What [`draw_world`] adds besides the shapes.
#[derive(Debug, Clone, Copy, Default)]
pub struct PhysicsDebugOptions {
    /// An arrow for each moving body's velocity, as far as it goes in a tenth of a second.
    pub velocities: bool,
}

/// Outlines the bodies of `world` that `show` accepts.
pub fn draw_world(
    world: &PhysicsWorld,
    debug: &mut DebugDraw,
    options: PhysicsDebugOptions,
    mut show: impl FnMut(BodyHandle) -> bool,
) {
    for (handle, shape, motion) in world.bodies() {
        if !show(handle) {
            continue;
        }
        let Some(state) = world.body(handle) else {
            continue;
        };
        let color = match motion {
            Motion::Static => STATIC_COLOR,
            Motion::Kinematic => KINEMATIC_COLOR,
            Motion::Dynamic if state.active => AWAKE_COLOR,
            Motion::Dynamic => ASLEEP_COLOR,
        };
        let position = state.position.as_vec3();
        let transform = Affine3A::from_rotation_translation(state.rotation, position);
        match shape.kind() {
            ShapeKind::Cuboid { half_extents } => debug.cuboid(&transform, *half_extents, color),
            ShapeKind::Sphere { radius } => debug.sphere(position, state.rotation, *radius, color),
            ShapeKind::Capsule {
                half_height,
                radius,
            } => debug.capsule(&transform, *half_height, *radius, color),
            ShapeKind::ConvexHull { points } => {
                // The hull's points and a line from each to its nearest neighbour: enough to
                // see the shape and how it turns, without the hull's faces.
                let world_points: Vec<Vec3> = points
                    .iter()
                    .map(|p| transform.transform_point3(*p))
                    .collect();
                for (i, p) in world_points.iter().enumerate() {
                    let nearest = world_points
                        .iter()
                        .enumerate()
                        .filter(|(j, _)| *j != i)
                        .min_by(|a, b| {
                            p.distance_squared(*a.1)
                                .total_cmp(&p.distance_squared(*b.1))
                        });
                    if let Some((_, q)) = nearest {
                        debug.line(*p, *q, color);
                    }
                }
            }
        }
        if options.velocities && motion != Motion::Static && state.active {
            let v = state.linear_velocity;
            if v.length_squared() > 1e-4 {
                debug.arrow(position, position + v * 0.1, VELOCITY_COLOR);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_math::glam::DVec3;
    use fe_physics::{BodyDesc, PhysicsSettings, Shape};

    #[test]
    fn each_shape_is_outlined_in_its_motion_colour() {
        let mut world = PhysicsWorld::new(&PhysicsSettings::default(), None);
        let ground = world
            .add_body(&BodyDesc::static_body(
                Shape::cuboid(Vec3::new(5.0, 0.5, 5.0)),
                DVec3::new(0.0, -0.5, 0.0),
            ))
            .unwrap();
        let ball = world
            .add_body(
                &BodyDesc::dynamic(Shape::sphere(0.5), DVec3::new(0.0, 3.0, 0.0))
                    .with_velocity(Vec3::X, Vec3::ZERO),
            )
            .unwrap();
        let mut debug = DebugDraw::new();
        draw_world(
            &world,
            &mut debug,
            PhysicsDebugOptions { velocities: true },
            |_| true,
        );
        let colors: Vec<[f32; 3]> = debug
            .lines()
            .iter()
            .map(|l| [l.color[0], l.color[1], l.color[2]])
            .collect();
        assert_eq!(
            colors.iter().filter(|c| **c == STATIC_COLOR).count(),
            12,
            "the box"
        );
        assert!(
            colors.iter().filter(|c| **c == AWAKE_COLOR).count() > 12,
            "the sphere"
        );
        assert_eq!(
            colors.iter().filter(|c| **c == VELOCITY_COLOR).count(),
            5,
            "an arrow"
        );

        let mut only_ground = DebugDraw::new();
        draw_world(
            &world,
            &mut only_ground,
            PhysicsDebugOptions::default(),
            |h| h == ground,
        );
        assert_eq!(only_ground.len(), 12);
        let _ = ball;
    }
}
