use bevy::{
    math::{DQuat, DVec3},
    prelude::*,
};
use mujoco_rs::prelude::{MjSpec, MjtGeomBase, SpecItem};
use types::field_dimensions::FieldDimensions;

use crate::bevy_mujoco::MjcfObject;

pub(crate) const GOAL_HEIGHT: f64 = 1.6;
/// Tubes that carry the net behind the posts.
const TUBE_RADIUS: f64 = 0.02;
/// The net is soft: a hard shot sinks in by a few centimeters before it drops.
const NET_THICKNESS: f64 = 0.4;
/// Collision bit that only balls respond to, so robots never trip over an invisible panel.
pub(crate) const NET_COLLISION: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GoalDimensions {
    inner_width: f64,
    post_diameter: f64,
    pub(crate) depth: f64,
    pub(crate) height: f64,
}

impl GoalDimensions {
    /// Distance between the centers of the posts.
    pub(crate) fn span(self) -> f64 {
        self.inner_width + self.post_diameter
    }

    /// How far the side tubes run back below the crossbar's height before they slope down.
    fn top_depth(self) -> f64 {
        (0.5 * self.depth).max(0.4).min(self.depth)
    }
}

impl From<&FieldDimensions> for GoalDimensions {
    fn from(dimensions: &FieldDimensions) -> Self {
        Self {
            inner_width: dimensions.goal_inner_width as f64,
            post_diameter: dimensions.goal_post_diameter as f64,
            depth: dimensions.goal_depth as f64,
            height: GOAL_HEIGHT,
        }
    }
}

pub(crate) fn mjcf_object(dimensions: GoalDimensions) -> MjcfObject {
    MjcfObject::from_factory(move || goal_spec(dimensions), "goal")
        .with_mocap_body("goal")
        .grounded()
}

pub(crate) fn goal_spec(dimensions: GoalDimensions) -> Result<MjSpec, String> {
    let mut spec = MjSpec::new();
    let body = spec
        .world_body_mut()
        .add_body()
        .with_name("goal")
        .with_mocap(true);
    // The bend in the side tubes is a plain corner here.
    let [top, height] = [dimensions.top_depth(), dimensions.height].map(|side| side as f32);
    let corners = [Vec2::new(0.0, height), Vec2::new(top, height)];
    let tubes = mouth(dimensions).into_iter();
    for (index, tube) in tubes.chain(net_frame(dimensions, &corners)).enumerate() {
        let geom = body.add_geom();
        geom.set_name(&format!("part_{index}"))
            .map_err(|error| error.to_string())?;
        let (position, rotation) = tube.pose();
        geom.with_type(tube.kind)
            .with_size([tube.radius, tube.from.distance(tube.to) / 2.0, 0.0])
            .with_pos(position)
            .with_quat(rotation)
            .with_rgba([1.0, 1.0, 1.0, 1.0]);
    }
    for (name, half_size, position, lean) in catch_panels(dimensions) {
        let geom = body.add_geom();
        geom.set_name(name).map_err(|error| error.to_string())?;
        geom.with_type(MjtGeomBase::mjGEOM_BOX)
            .with_size(half_size)
            .with_pos(position)
            .with_quat([(lean / 2.0).cos(), 0.0, (lean / 2.0).sin(), 0.0])
            // Fully transparent geoms also stay invisible to the camera model's rays.
            .with_rgba([1.0, 1.0, 1.0, 0.0])
            .with_density(0.0)
            .with_contype(NET_COLLISION)
            .with_conaffinity(0)
            // Outranks the ball's own bouncy contact parameters.
            .with_priority(2)
            // Friction would spin a falling ball so that it rolls back out.
            .with_friction([0.0; 3])
            // Heavily damped: the net swallows the shot instead of springing back.
            .with_solref([0.01, 60.0])
            .with_solimp([0.5, 0.95, 0.12, 0.5, 2.0]);
    }
    Ok(spec)
}

/// Name, half size, position and how far the panel leans back.
type CatchPanel = (&'static str, [f64; 3], [f64; 3], f64);

/// Boxes just outside the net that stop a ball coming from inside: back, roof and sides.
fn catch_panels(goal: GoalDimensions) -> [CatchPanel; 4] {
    // The sides start where a ball has fully crossed the line, so a ball that leaves the
    // field right next to a post never touches them.
    const SETBACK: f64 = 0.22;
    // The back panel catches a ball before it rebounds from the bar on the ground.
    const INSET: f64 = 0.06;
    let half = NET_THICKNESS / 2.0;
    let half_span = goal.span() / 2.0;
    let half_depth = (goal.depth - SETBACK) / 2.0;
    let center = -SETBACK - half_depth;
    let middle = goal.height / 2.0;
    // The back leans against the sloping tubes.
    let lean = (goal.depth - goal.top_depth()).atan2(goal.height);
    let outward = half - INSET;
    let back = [
        -(goal.depth + goal.top_depth()) / 2.0 - outward * lean.cos(),
        0.0,
        middle + outward * lean.sin(),
    ];
    let side = |name, y| (name, [half_depth, half, middle], [center, y, middle], 0.0);
    [
        (
            "net_back",
            [half, half_span, middle / lean.cos()],
            back,
            lean,
        ),
        (
            "net_roof",
            [half_depth, half_span, 0.05],
            [center, 0.0, goal.height + 0.05],
            0.0,
        ),
        side("net_left", half_span + half),
        side("net_right", -half_span - half),
    ]
}

/// A round part of the frame between two points in MuJoCo's coordinates.
struct Tube {
    kind: MjtGeomBase,
    radius: f64,
    from: DVec3,
    to: DVec3,
}

impl Tube {
    fn thin(from: DVec3, to: DVec3) -> Self {
        Self {
            kind: MjtGeomBase::mjGEOM_CAPSULE,
            radius: TUBE_RADIUS,
            from,
            to,
        }
    }

    /// Position and rotation for MuJoCo, whose tubes point along Z.
    fn pose(&self) -> ([f64; 3], [f64; 4]) {
        let along = (self.to - self.from).normalize();
        let DQuat { x, y, z, w } = DQuat::from_rotation_arc(DVec3::Z, along);
        (((self.from + self.to) / 2.0).to_array(), [w, x, y, z])
    }
}

/// Posts and crossbar.
fn mouth(goal: GoalDimensions) -> [Tube; 3] {
    let side = goal.span() / 2.0;
    let tube = |kind, from, to| Tube {
        kind,
        radius: goal.post_diameter / 2.0,
        from: DVec3::from(from),
        to: DVec3::from(to),
    };
    let post = |y| {
        let top = [0.0, y, goal.height];
        tube(MjtGeomBase::mjGEOM_CYLINDER, [0.0, y, 0.0], top)
    };
    let (left, right) = ([0.0, side, goal.height], [0.0, -side, goal.height]);
    let bar = tube(MjtGeomBase::mjGEOM_CAPSULE, left, right);
    [post(-side), post(side), bar]
}

/// The thin tubes that carry the net: a bar on the ground at the back, and on both sides the
/// `profile` from the crossbar to that bar and back along the ground.
fn net_frame(goal: GoalDimensions, profile: &[Vec2]) -> Vec<Tube> {
    let side = goal.span() / 2.0;
    let ends = [goal.depth, 0.0].map(|depth| Vec2::new(depth as f32, TUBE_RADIUS as f32));
    let outline = [profile, &ends].concat();
    let at = |point: Vec2, y| DVec3::new(-f64::from(point.x), y, point.y.into());
    let mut tubes = vec![Tube::thin(at(ends[0], side), at(ends[0], -side))];
    for y in [-side, side] {
        let sections = outline.windows(2);
        tubes.extend(sections.map(|pair| Tube::thin(at(pair[0], y), at(pair[1], y))));
    }
    tubes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bevy_mujoco::from_mujoco;

    #[test]
    fn goal_primitives_use_radian_rotations() {
        let mut spec = goal_spec(GoalDimensions::from(&FieldDimensions::SPL_2025)).unwrap();
        let model = spec.compile().unwrap();
        assert_eq!(model.geom_type().len(), 14);

        let axis = |geom| {
            let transform = from_mujoco(model.geom_pos()[geom], model.geom_quat()[geom]);
            transform.rotation * Vec3::Y
        };
        assert!(axis(0).abs().abs_diff_eq(Vec3::Y, 1e-5));
        assert!(axis(2).abs().abs_diff_eq(Vec3::Z, 1e-5));
        assert!(axis(4).abs().abs_diff_eq(Vec3::X, 1e-5));
        // The side tube slopes down towards the back.
        let slope = axis(5);
        assert!(slope.x * slope.y > 0.0, "{slope}");
    }
}
