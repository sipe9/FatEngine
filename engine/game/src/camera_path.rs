//! `--camera-path` (GI v2 step 0, `docs/research/gi-v2-design.md`): the camera moves along keys
//! instead of following the game, so a measurement (`fe gi-stability`) sees the same motion in
//! every run: walks, fast strafes, flights, quick turns, flicks.
//!
//! The file is JSON: `{"keys": [{"tick": 0, "position": [x, y, z], "yaw": 0, "pitch": 0}, ...]}`,
//! keys in tick order. Between keys position, yaw and pitch go linearly, so a turn of 360° in
//! a second is two keys 60 ticks apart with yaws 360 apart. Yaw 0 looks along −Z, positive yaw
//! turns towards +X; pitch is up from the horizon. Before the first key the camera holds the
//! first; after the last, the last. The game's field of view and clip planes are kept.

use std::path::Path;

use fe_math::{Camera, Vec3};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct CameraKey {
    pub tick: u64,
    pub position: [f32; 3],
    /// Degrees.
    pub yaw: f32,
    /// Degrees.
    pub pitch: f32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CameraPath {
    pub keys: Vec<CameraKey>,
}

impl CameraPath {
    /// Reads a path file: at least one key, ticks increasing.
    pub fn load(path: &Path) -> Result<CameraPath, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("camera path {}: {e}", path.display()))?;
        CameraPath::parse(&text).map_err(|e| format!("camera path {}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Result<CameraPath, String> {
        let path: CameraPath = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if path.keys.is_empty() {
            return Err("no keys".to_owned());
        }
        if path.keys.windows(2).any(|w| w[1].tick <= w[0].tick) {
            return Err("keys must be in increasing tick order".to_owned());
        }
        Ok(path)
    }

    /// The camera at `tick`: `base` (the game's) moved to the path's position and direction.
    pub fn camera(&self, tick: u64, base: &Camera) -> Camera {
        let (position, yaw, pitch) = self.pose(tick);
        let (yaw, pitch) = (yaw.to_radians(), pitch.to_radians());
        let direction = Vec3::new(
            yaw.sin() * pitch.cos(),
            pitch.sin(),
            -yaw.cos() * pitch.cos(),
        );
        Camera {
            position,
            target: position + direction,
            up: Vec3::Y,
            ..*base
        }
    }

    fn pose(&self, tick: u64) -> (Vec3, f32, f32) {
        let key = |k: &CameraKey| (Vec3::from(k.position), k.yaw, k.pitch);
        let first = &self.keys[0];
        if tick <= first.tick {
            return key(first);
        }
        for pair in self.keys.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if tick <= b.tick {
                let t = (tick - a.tick) as f32 / (b.tick - a.tick) as f32;
                let (pa, ya, qa) = key(a);
                let (pb, yb, qb) = key(b);
                return (pa.lerp(pb, t), ya + (yb - ya) * t, qa + (qb - qa) * t);
            }
        }
        key(self.keys.last().expect("checked not empty"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path() -> CameraPath {
        CameraPath::parse(
            r#"{"keys": [
                {"tick": 10, "position": [0, 1, 0], "yaw": 0, "pitch": 0},
                {"tick": 70, "position": [6, 1, 0], "yaw": 360, "pitch": 0},
                {"tick": 80, "position": [6, 1, 0], "yaw": 360, "pitch": 30}
            ]}"#,
        )
        .expect("parses")
    }

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-4
    }

    #[test]
    fn holds_before_the_first_key_and_after_the_last() {
        let base = Camera::default();
        let p = path();
        let start = p.camera(0, &base);
        assert!(close(start.position, Vec3::new(0.0, 1.0, 0.0)));
        assert!(close(
            start.target - start.position,
            Vec3::new(0.0, 0.0, -1.0)
        ));
        assert_eq!(p.camera(500, &base).position, p.camera(80, &base).position);
    }

    #[test]
    fn moves_and_turns_linearly_between_keys() {
        let base = Camera::default();
        let p = path();
        // A quarter of the way: 1.5 m along +X, turned 90° to look along +X.
        let c = p.camera(25, &base);
        assert!(close(c.position, Vec3::new(1.5, 1.0, 0.0)));
        assert!(close(c.target - c.position, Vec3::new(1.0, 0.0, 0.0)));
        // Half way: looking along +Z.
        let c = p.camera(40, &base);
        assert!(close(c.target - c.position, Vec3::new(0.0, 0.0, 1.0)));
        // Pitch up 30° at the end.
        let c = p.camera(80, &base);
        let d = c.target - c.position;
        assert!((d.y - 0.5).abs() < 1e-4, "{d}");
    }

    #[test]
    fn keeps_the_games_lens() {
        let base = Camera {
            fov_y: 1.1,
            near: 0.3,
            far: 900.0,
            ..Camera::default()
        };
        let c = path().camera(40, &base);
        assert_eq!((c.fov_y, c.near, c.far), (1.1, 0.3, 900.0));
    }

    #[test]
    fn refuses_empty_and_unordered_paths() {
        assert!(CameraPath::parse(r#"{"keys": []}"#).is_err());
        assert!(
            CameraPath::parse(
                r#"{"keys": [
                    {"tick": 5, "position": [0, 0, 0], "yaw": 0, "pitch": 0},
                    {"tick": 5, "position": [1, 0, 0], "yaw": 0, "pitch": 0}
                ]}"#
            )
            .is_err()
        );
    }
}
