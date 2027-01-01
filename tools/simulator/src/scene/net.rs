//! Goal nets as cloth: hanging twine that bulges around balls and robots.
//!
//! Only the look is simulated here. The goal's soft catch panels stop the ball in MuJoCo.
use bevy::{
    asset::{RenderAssetUsages, embedded_asset},
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::AsBindGroup,
    shader::ShaderRef,
};

use super::{ball::Ball, goal::GoalDimensions, mesh::MeshParts, object::ObjectPart};
use crate::team::Team;

pub type NetMaterial = ExtendedMaterial<StandardMaterial, NetExtension>;

#[derive(Asset, AsBindGroup, TypePath, Clone, Default)]
pub struct NetExtension {}

impl MaterialExtension for NetExtension {
    fn fragment_shader() -> ShaderRef {
        "embedded://simulator/scene/net.wesl".into()
    }

    fn prepass_fragment_shader() -> ShaderRef {
        Self::fragment_shader()
    }
}

const STEP: f32 = 1.0 / 60.0;
const SPACING: f32 = 0.11;
/// Mesh size of the twine; one unit of the UV coordinates.
const CELL: f32 = 0.1;
/// Twine is a little longer than the frame, so the net hangs instead of being taut.
const SLACK: f32 = 1.022;
const GROUND: f32 = 0.02;
const DAMPING: f32 = 0.965;
const ITERATIONS: usize = 5;
/// Steps without contact or visible motion before the cloth stops costing anything.
const SETTLED: u32 = 30;

#[derive(Component, Default)]
pub struct Net {
    sheets: MeshParts,
    previous: Vec<Vec3>,
    fixed: Vec<bool>,
    links: Vec<(u32, u32, f32)>,
    reach: (Vec3, Vec3),
    still: u32,
    pending: f32,
}

impl Net {
    /// One sheet over the roof and down the back and one on either side, in goal coordinates.
    /// They are tied to the frame along their edges.
    pub fn new(goal: GoalDimensions) -> Self {
        let [width, height, depth] = [goal.span(), goal.height, goal.depth].map(|v| v as f32);
        let mut net = Self {
            reach: (
                Vec3::new(-depth - 0.35, -0.35, -width / 2.0 - 0.35),
                Vec3::new(0.1, height + 0.3, width / 2.0 + 0.35),
            ),
            ..default()
        };
        let profile = goal.profile();
        let length = profile.windows(2).map(|p| p[0].distance(p[1])).sum::<f32>();
        net.panel(width, length, |z, along| {
            let point = walk(&profile, along);
            Vec3::new(-point.x, point.y, z - width / 2.0)
        });
        for z in [-width / 2.0, width / 2.0] {
            net.panel(depth, height, |x, y| {
                Vec3::new(-depth_at(&profile, y) * x / depth, y, z)
            });
        }
        net.previous = net.sheets.positions.clone();
        net
    }

    /// A sheet of about `width` by `height`; `at` maps it into place.
    fn panel(&mut self, width: f32, height: f32, at: impl Fn(f32, f32) -> Vec3) {
        let base = self.sheets.positions.len() as u32;
        let [columns, rows] = [width, height].map(|edge| (edge / SPACING).round().max(2.0) as u32);
        // Whole meshes, so that twine runs along every edge.
        let cells = (Vec2::new(width, height) / CELL).round();
        for row in 0..=rows {
            for column in 0..=columns {
                let share = Vec2::new(column as f32 / columns as f32, row as f32 / rows as f32);
                let position = at(width * share.x, height * share.y);
                self.sheets.positions.push(position);
                self.sheets.uvs.push(cells * share);
                self.fixed
                    .push(row == 0 || row == rows || column == 0 || column == columns);
            }
        }
        for row in 0..=rows {
            for column in 0..=columns {
                let node = base + row * (columns + 1) + column;
                let above = node + columns + 1;
                if column < columns {
                    self.link(node, node + 1);
                }
                if row < rows {
                    self.link(node, above);
                }
                if column < columns && row < rows {
                    self.sheets
                        .indices
                        .extend([node, node + 1, above + 1, node, above + 1, above]);
                }
            }
        }
    }

    fn link(&mut self, a: u32, b: u32) {
        let [from, to] = [a, b].map(|node| self.sheets.positions[node as usize]);
        let length = from.distance(to);
        self.links.push((a, b, length * SLACK));
    }

    fn step(&mut self, bodies: &[(Vec3, f32)]) {
        let positions = &mut self.sheets.positions;
        let mut fastest = 0.0_f32;
        let nodes = positions.iter_mut().zip(&mut self.previous);
        for ((position, previous), fixed) in nodes.zip(&self.fixed) {
            if *fixed {
                continue;
            }
            let motion = (*position - *previous) * DAMPING;
            *previous = *position;
            *position += motion + Vec3::NEG_Y * 9.81 * STEP * STEP;
            // Spare twine rests on the ground.
            position.y = position.y.max(GROUND);
            fastest = fastest.max(motion.length_squared());
        }
        for _ in 0..ITERATIONS {
            for &(a, b, rest) in &self.links {
                let [a, b] = [a as usize, b as usize];
                let offset = positions[b] - positions[a];
                let length = offset.length();
                // Twine only pulls.
                if length <= rest || (self.fixed[a] && self.fixed[b]) {
                    continue;
                }
                let correction = offset * (1.0 - rest / length);
                let tied = self.fixed[a] || self.fixed[b];
                let share = if tied { 1.0 } else { 0.5 };
                if !self.fixed[a] {
                    positions[a] += correction * share;
                }
                if !self.fixed[b] {
                    positions[b] -= correction * share;
                }
            }
            for &(center, radius) in bodies {
                for (position, fixed) in positions.iter_mut().zip(&self.fixed) {
                    let offset = *position - center;
                    if !fixed && offset.length_squared() < radius * radius {
                        *position = center + offset.normalize_or(Vec3::NEG_X) * radius;
                    }
                }
            }
        }
        // Below 0.1 mm per step nothing visibly moves.
        self.still = if bodies.is_empty() && fastest < 1e-8 {
            self.still + 1
        } else {
            0
        };
    }

    pub fn mesh(&self) -> Mesh {
        let mut mesh = self.sheets.clone().finish();
        // Bevy does not upload a mesh again that only exists on the GPU.
        mesh.asset_usage = RenderAssetUsages::default();
        mesh.compute_smooth_normals();
        mesh
    }
}

/// The point `along` meters down a line.
fn walk(line: &[Vec2], mut along: f32) -> Vec2 {
    for pair in line.windows(2) {
        let length = pair[0].distance(pair[1]);
        if along <= length {
            return pair[0].lerp(pair[1], along / length);
        }
        along -= length;
    }
    line[line.len() - 1]
}

/// How deep the goal is at a height.
fn depth_at(profile: &[Vec2], height: f32) -> f32 {
    profile
        .windows(2)
        .rev()
        .find(|pair| height < pair[0].y)
        .map_or(profile[1].x, |pair| {
            let share = (height - pair[1].y) / (pair[0].y - pair[1].y);
            pair[1].x + (pair[0].x - pair[1].x) * share.max(0.0)
        })
}

pub fn material() -> NetMaterial {
    NetMaterial {
        base: StandardMaterial {
            base_color: Color::srgb(0.95, 0.95, 0.93),
            perceptual_roughness: 0.9,
            alpha_mode: AlphaMode::Blend,
            double_sided: true,
            cull_mode: None,
            ..default()
        },
        extension: NetExtension {},
    }
}

pub struct NetPlugin;

impl Plugin for NetPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "net.wesl");
        app.add_plugins(MaterialPlugin::<NetMaterial>::default())
            .add_systems(
                PostUpdate,
                simulate
                    .run_if(resource_exists::<crate::team::Team>)
                    .after(TransformSystems::Propagate),
            );
    }
}

fn simulate(
    mut nets: Query<(&mut Net, &GlobalTransform, &Mesh3d)>,
    balls: Query<&Transform, With<Ball>>,
    parts: Query<&Transform, With<ObjectPart>>,
    mut meshes: ResMut<Assets<Mesh>>,
    team: Res<Team>,
    time: Res<Time>,
) {
    let ball_radius = team.configuration().field.dimensions.ball_radius;
    for (mut net, transform, mesh) in &mut nets {
        let to_goal = transform.affine().inverse();
        let (low, high) = net.reach;
        let bodies: Vec<_> = balls
            .iter()
            // Slightly inflated, because twine between two nodes also rests on the ball.
            .map(|ball| (ball.translation, ball_radius + 0.03))
            .chain(parts.iter().map(|part| (part.translation, 0.09)))
            .map(|(position, radius)| (to_goal.transform_point3(position), radius))
            .filter(|(position, _)| position.cmpge(low).all() && position.cmple(high).all())
            .collect();
        if bodies.is_empty() && net.still > SETTLED {
            continue;
        }
        net.pending = (net.pending + time.delta_secs()).min(4.0 * STEP);
        if net.pending < STEP {
            continue;
        }
        while net.pending >= STEP {
            net.pending -= STEP;
            net.step(&bodies);
        }
        if let Some(mut mesh) = meshes.get_mut(&mesh.0) {
            *mesh = net.mesh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use types::field_dimensions::FieldDimensions;

    #[test]
    fn net_settles_then_bulges_around_a_ball_and_stays_tied_to_the_frame() {
        let mut net = Net::new(GoalDimensions::from(&FieldDimensions::SPL_2025));
        let tied: Vec<_> = net.sheets.positions.clone();
        for _ in 0..1200 {
            net.step(&[]);
        }
        assert!(net.still > SETTLED, "an untouched net must stop simulating");
        let back = |net: &Net| {
            net.sheets
                .positions
                .iter()
                .map(|p| p.x)
                .fold(f32::INFINITY, f32::min)
        };
        let resting = back(&net);
        for step in 0..60 {
            let inside = 0.3 * (1.0 - step as f32 / 60.0);
            net.step(&[(Vec3::new(resting + inside, 0.6, 0.0), 0.13)]);
        }
        assert!(
            back(&net) < resting - 0.08,
            "the ball must push the net outwards"
        );
        assert!(net.sheets.positions.iter().all(|p| p.is_finite()));
        for ((position, start), fixed) in net.sheets.positions.iter().zip(&tied).zip(&net.fixed) {
            assert!(!fixed || position == start);
        }
    }
}
