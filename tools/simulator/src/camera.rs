//! The scene camera orbits a point on the pitch. Presets move that orbit smoothly.
use bevy::prelude::*;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use crate::{
    FieldConfiguration,
    scene::stadium::{APRON, pitch_half_extent},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Broadcast,
    Above,
    BehindGoal,
    Follow,
}
impl View {
    pub const ALL: [Self; 4] = [Self::Broadcast, Self::Above, Self::BehindGoal, Self::Follow];
    pub fn label(self) -> &'static str {
        match self {
            Self::Broadcast => "Broadcast",
            Self::Above => "From above",
            Self::BehindGoal => "Behind the goal",
            Self::Follow => "Follow the selected player",
        }
    }
}

/// The lowest point to look at, about the height of the ball.
const GROUND: f32 = 0.1;
/// Lines of sight at this height above the front of a stand clear its cheering first row.
const CROWD: f32 = 2.4;

#[derive(Clone, Copy, Debug)]
pub struct Orbit {
    pub target: Vec3,
    pub yaw: f32,
    /// Elevation above the horizon; always positive, so the camera stays above ground.
    pub pitch: f32,
    pub distance: f32,
}
impl Orbit {
    /// The preset for a field. `pose` is the followed player, `side` the sign of the own goal.
    pub fn preset(
        view: View,
        field: &FieldConfiguration,
        fov: f32,
        aspect: f32,
        pose: Option<Transform>,
        side: f32,
    ) -> Self {
        // Looking beyond the center leaves the far stand above the pitch.
        let framed = |pitch, z| {
            let mut orbit = Self {
                target: Vec3::new(0.0, 0.0, z),
                yaw: 0.0,
                pitch,
                distance: 0.0,
            };
            orbit.frame(field, fov, aspect);
            orbit
        };
        match (view, pose) {
            (View::Above, _) => framed(1.53, 0.0),
            (View::BehindGoal, _) => {
                let length = field.dimensions.length;
                Self {
                    target: Vec3::new(side * length * 0.38, 0.0, 0.0),
                    yaw: side * FRAC_PI_2,
                    pitch: 0.42,
                    distance: length * 0.12 + field.dimensions.goal_depth + 3.8,
                }
            }
            (View::Follow, Some(pose)) => {
                let forward = pose.rotation * Vec3::X;
                Self {
                    target: pose.translation.with_y(0.55),
                    yaw: (-forward.x).atan2(-forward.z),
                    pitch: 0.26,
                    distance: 3.4,
                }
            }
            (View::Broadcast | View::Follow, _) => {
                // The further away, the flatter the view: rise until it clears the near crowd.
                let mut pitch = 0.48;
                loop {
                    let orbit = framed(pitch, -0.12 * field.dimensions.width);
                    if pitch > 0.8 || orbit.height_above_stand(field) > CROWD {
                        break orbit;
                    }
                    pitch += 0.02;
                }
            }
        }
    }

    /// How high the line of sight to the near touchline passes the front of the stand.
    fn height_above_stand(&self, field: &FieldConfiguration) -> f32 {
        let eye = self.transform().translation;
        let touchline = field.dimensions.width / 2.0;
        let stand = pitch_half_extent(&field.dimensions).y + APRON;
        eye.y * (stand - touchline) / (eye.z - touchline)
    }

    /// Back off until the pitch and both goals fit, leaving the edges to the interface.
    fn frame(&mut self, field: &FieldConfiguration, fov: f32, aspect: f32) {
        let dimensions = &field.dimensions;
        let half_length =
            dimensions.length / 2.0 + dimensions.border_strip_width.max(dimensions.goal_depth);
        let half_width = dimensions.width / 2.0 + dimensions.border_strip_width;
        let scale = (fov / 2.0).tan();
        let into_view = self.rotation().inverse();
        self.distance = 0.0;
        for x in [-half_length, half_length] {
            for z in [-half_width, half_width] {
                for y in [0.0, field.goal_height + dimensions.goal_post_diameter / 2.0] {
                    let point = into_view * (Vec3::new(x, y, z) - self.target);
                    let needed = (point.x.abs() / (scale * aspect * 0.92))
                        .max(point.y.abs() / (scale * 0.86));
                    self.distance = self.distance.max(needed + point.z);
                }
            }
        }
    }

    fn rotation(&self) -> Quat {
        Quat::from_euler(EulerRot::YXZ, self.yaw, -self.pitch, 0.0)
    }

    pub fn transform(&self) -> Transform {
        let rotation = self.rotation();
        Transform::from_translation(self.target + rotation * Vec3::Z * self.distance)
            .with_rotation(rotation)
    }

    /// Orbit whatever the camera looks at, for example after flying.
    pub fn looking_from(camera: &Transform) -> Self {
        let forward = *camera.forward();
        let (yaw, pitch, _) = camera.rotation.to_euler(EulerRot::YXZ);
        let to_ground = (camera.translation.y - GROUND) / -forward.y;
        let distance = if forward.y < 0.0 {
            to_ground.clamp(1.0, 25.0)
        } else {
            5.0
        };
        let mut orbit = Self {
            target: camera.translation + forward * distance,
            yaw,
            pitch: -pitch,
            distance,
        };
        orbit.limit();
        orbit
    }

    pub fn rotate(&mut self, points: Vec2) {
        self.yaw -= points.x * 0.006;
        self.pitch += points.y * 0.006;
        self.limit();
    }

    /// Move so that the ground follows the pointer; `points` is relative to the view's height.
    pub fn pan(&mut self, points: Vec2, fov: f32) {
        let meters = points * 2.0 * (fov / 2.0).tan() * self.distance;
        let heading = Quat::from_rotation_y(self.yaw);
        self.target -= heading * Vec3::X * meters.x;
        self.target -= heading * Vec3::Z * (meters.y / self.pitch.sin().max(0.3));
        self.limit();
    }

    /// Scale the distance, keeping the ground below the pointer in place.
    pub fn zoom(&mut self, factor: f32, focus: Option<Vec3>) {
        let before = self.distance;
        self.distance *= factor;
        self.limit();
        if let Some(focus) = focus {
            self.target = focus.lerp(self.target, self.distance / before);
            self.limit();
        }
    }

    fn limit(&mut self) {
        self.pitch = self.pitch.clamp(0.03, 1.54);
        self.distance = self.distance.clamp(0.8, 60.0);
        self.target = self
            .target
            .clamp(Vec3::new(-25.0, GROUND, -25.0), Vec3::new(25.0, 3.0, 25.0));
    }

    pub fn approach(&mut self, goal: &Self, amount: f32) {
        self.target = self.target.lerp(goal.target, amount);
        // Turn the short way around.
        self.yaw += ((goal.yaw - self.yaw + PI).rem_euclid(TAU) - PI) * amount;
        self.pitch += (goal.pitch - self.pitch) * amount;
        self.distance += (goal.distance - self.distance) * amount;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_presets_frame_every_field() {
        let fov = PerspectiveProjection::default().fov;
        let scale = (fov / 2.0).tan();
        for (location, field) in FieldConfiguration::all() {
            let dimensions = field.dimensions;
            let half_length = dimensions.length / 2.0 + dimensions.goal_depth;
            let half_width = dimensions.width / 2.0;
            for aspect in [0.5, 1.0, 16.0 / 9.0] {
                for view in [View::Broadcast, View::Above] {
                    let pose = Orbit::preset(view, &field, fov, aspect, None, -1.0).transform();
                    let corner = |bit: u8| {
                        let sign = |mask| if bit & mask == 0 { -1.0 } else { 1.0 };
                        let height = field.goal_height * (sign(4) + 1.0) / 2.0;
                        Vec3::new(half_length * sign(1), height, half_width * sign(2))
                    };
                    for point in (0..8).map(corner) {
                        let point = pose.rotation.inverse() * (point - pose.translation);
                        let screen = point.xy().abs() / -point.z / scale;
                        assert!(
                            point.z < 0.0 && screen.x < aspect && screen.y < 1.0,
                            "{location}, {view:?}, aspect {aspect}: {screen}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn broadcast_looks_over_the_near_crowd() {
        let fov = PerspectiveProjection::default().fov;
        for (location, field) in FieldConfiguration::all() {
            for aspect in [0.5, 1.0, 16.0 / 9.0, 2.4] {
                let orbit = Orbit::preset(View::Broadcast, &field, fov, aspect, None, -1.0);
                let height = orbit.height_above_stand(&field);
                assert!(
                    height > CROWD,
                    "{location}, aspect {aspect}: the touchline is seen {height} m above the wall"
                );
            }
        }
    }

    #[test]
    fn zoom_keeps_the_pointed_ground_in_place_and_flying_round_trips() {
        let mut orbit = Orbit {
            target: Vec3::new(1.0, 0.1, 2.0),
            yaw: 0.7,
            pitch: 0.6,
            distance: 9.0,
        };
        let restored = Orbit::looking_from(&orbit.transform()).transform();
        assert!(
            restored
                .translation
                .abs_diff_eq(orbit.transform().translation, 1e-3)
        );
        let focus = Vec3::new(-1.0, 0.1, 0.5);
        let direction = |orbit: &Orbit| {
            let camera = orbit.transform();
            camera.rotation.inverse() * (focus - camera.translation).normalize()
        };
        let before = direction(&orbit);
        orbit.zoom(0.6, Some(focus));
        assert!(direction(&orbit).abs_diff_eq(before, 1e-3));
    }
}
