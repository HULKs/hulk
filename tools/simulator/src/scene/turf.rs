//! The playing surface: turf, lines and paved surroundings, with grass blades all over the pitch.
use std::f32::consts::FRAC_1_SQRT_2;

use bevy::{
    asset::{RenderAssetUsages, embedded_asset},
    camera::{primitives::Aabb, visibility::NoAutoAabb},
    image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor},
    light::NotShadowCaster,
    pbr::{ExtendedMaterial, MaterialExtension},
    platform::collections::HashMap,
    prelude::*,
    render::render_resource::{AsBindGroup, Extent3d, ShaderType, TextureDimension, TextureFormat},
    shader::ShaderRef,
};
use bevy_egui::EguiPostUpdateSet;
use types::field_dimensions::FieldDimensions;

use super::{
    Graphics, Quality, ball::Ball, crowd::Random, mesh::MeshParts, robot::RobotFoot, stadium,
    visual::ObjectVisualAssets,
};
use crate::team::Team;

type TurfMaterial = ExtendedMaterial<StandardMaterial, TurfExtension>;

const STRIPE_WIDTH: f32 = 1.45;
/// Distance between neighbouring blades close to the camera.
const SPACING: f32 = 0.0033;
/// Every blade up to this distance is drawn. Beyond, they thin out and widen in turn.
const FULL_DENSITY: f32 = 1.2;
/// Seen along the ground, blades hide each other and this fraction of them suffices.
const GRAZING: f32 = 0.3;
/// From about this distance on, blades are too small to stand out and thin out faster.
const SPARSE_RANGE: f32 = 10.0;
/// Blades per side of a patch. The shader wraps the grid with a bit mask.
const CELLS: i32 = 64;
const _: () = assert!(CELLS > 0 && (CELLS as u32).is_power_of_two());
const PATCH_SIDE: f32 = CELLS as f32 * SPACING;
/// Each level doubles the spacing. The roots of a level are a subset of the finer one.
const LEVELS: u8 = 4;
/// Four mesh densities spaced evenly on a log scale down to the next grid (1/4).
const DENSITIES: [f32; 4] = [1.0, FRAC_1_SQRT_2, 0.5, 0.5 * FRAC_1_SQRT_2];
/// Feet and balls press down the grass up to this distance.
const PRESS_RADIUS: f32 = 8.0;
/// Matches `Turf::pressed` in turf.wesl.
const MAX_PRESSED: usize = 24;

/// The bands of one half between the halfway line, penalty area, goal area and goal line: how
/// long each is and how many mown stripes it holds, so that stripes end at the lines.
fn stripes(field: &FieldDimensions) -> [(f32, u8); 3] {
    [
        field.length / 2.0 - field.penalty_area_length,
        field.penalty_area_length - field.goal_box_area_length,
        field.goal_box_area_length,
    ]
    .map(|length| (length, (length / STRIPE_WIDTH).round().max(1.0) as u8))
}

/// Where the mown stripes of one half begin and end, from the halfway line to the goal line.
pub fn stripe_edges(field: &FieldDimensions) -> Vec<f32> {
    let mut edges = vec![0.0];
    let mut start = 0.0;
    for (length, count) in stripes(field) {
        edges.extend((1..=count).map(|i| start + length * f32::from(i) / f32::from(count)));
        start += length;
    }
    edges
}

#[derive(Asset, AsBindGroup, TypePath, Clone)]
struct TurfExtension {
    #[uniform(100)]
    turf: Turf,
    #[texture(101)]
    #[sampler(102)]
    grass: Handle<Image>,
    #[texture(103, filterable = false, visibility(vertex))]
    thresholds: Handle<Image>,
}

#[derive(ShaderType, Clone)]
struct Turf {
    field: Vec3,
    contact_count: u32,
    areas: Vec4,
    marks: Vec4,
    blades: Vec4,
    stripes: Vec4,
    bowl: Vec4,
    pressed: [Imprint; MAX_PRESSED],
}

impl From<&FieldDimensions> for Turf {
    fn from(field: &FieldDimensions) -> Self {
        Self {
            field: Vec3::new(field.length / 2.0, field.width / 2.0, field.line_width),
            contact_count: 0,
            areas: Vec4::new(
                field.penalty_area_length,
                field.penalty_area_width / 2.0,
                field.goal_box_area_length,
                field.goal_box_area_width / 2.0,
            ),
            marks: Vec4::new(
                field.penalty_marker_distance,
                field.penalty_marker_size,
                field.center_circle_diameter / 2.0,
                field.corner_arc_radius,
            ),
            blades: Vec4::new(SPACING, FULL_DENSITY, GRAZING, SPARSE_RANGE),
            stripes: Vec3::from(stripes(field).map(|(_, count)| f32::from(count)))
                .extend(STRIPE_WIDTH),
            bowl: (stadium::pitch_half_extent(field) + stadium::APRON)
                .extend(stadium::CORNER)
                .extend(0.0),
            pressed: [Imprint::default(); MAX_PRESSED],
        }
    }
}

impl MaterialExtension for TurfExtension {
    fn vertex_shader() -> ShaderRef {
        "embedded://simulator/scene/turf.wesl".into()
    }
    fn fragment_shader() -> ShaderRef {
        Self::vertex_shader()
    }
}

/// A square of grass in the grid of its level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Patch {
    level: u8,
    index: IVec2,
}

impl Patch {
    fn scale(self) -> f32 {
        f32::from(1u8 << self.level)
    }

    fn rect(self) -> Rect {
        let side = PATCH_SIDE * self.scale();
        let corner = self.index.as_vec2() * side;
        Rect::from_corners(corner, corner + side)
    }

    /// Start at the coarsest grid. Subdivide only where the camera needs more blades.
    fn cover(pitch: Rect, eye: Vec3, patches: &mut HashMap<Patch, usize>) {
        let level = LEVELS - 1;
        let side = PATCH_SIDE * f32::from(1u8 << level);
        let [min, max] = [pitch.min, pitch.max].map(|p| (p / side).floor().as_ivec2());
        for x in min.x..=max.x {
            for y in min.y..=max.y {
                Self {
                    level,
                    index: IVec2::new(x, y),
                }
                .divide(eye, pitch, patches);
            }
        }
    }

    fn divide(self, eye: Vec3, pitch: Rect, patches: &mut HashMap<Patch, usize>) {
        let rect = self.rect();
        if rect.intersect(pitch).is_empty() {
            return;
        }
        // Jitter can move roots by up to one cell. Include that margin
        // so a mesh change never removes a blade before the shader fades it out.
        let nearest = eye.xz().clamp(rect.min, rect.max);
        let range = (nearest.extend(0.0).distance(eye.xzy()) - SPACING * self.scale()).max(eye.y);
        // Each coarser grid has a quarter as many blades.
        let density = density(range, eye.y) * self.scale().powi(2);
        if self.level > 0 && density > 1.0 {
            for child in [IVec2::ZERO, IVec2::X, IVec2::Y, IVec2::ONE] {
                Self {
                    level: self.level - 1,
                    index: self.index * 2 + child,
                }
                .divide(eye, pitch, patches);
            }
        } else {
            let step = DENSITIES.iter().rposition(|&d| d >= density).unwrap_or(0);
            patches.insert(self, step);
        }
    }
}

/// Fraction of blades to draw. Values above one mean full coverage.
/// The shader applies the same curve per blade using the parameters in `Turf::blades`.
fn density(range: f32, height: f32) -> f32 {
    let steepness = height / range;
    let sparse = range / SPARSE_RANGE;
    FULL_DENSITY / range * GRAZING.lerp(1.0, steepness) / (1.0 + sparse * sparse)
}

/// The density below which a blade disappears, relative to its level.
/// Repeats every patch so that all patches can share the same meshes.
fn vanishing(cell: IVec2) -> f32 {
    let mut hash = (cell.x as u32).wrapping_mul(0x9e37_79b9)
        ^ (cell.y as u32).wrapping_mul(0x85eb_ca6b)
        ^ 0x27d4_eb2d;
    hash = (hash ^ (hash >> 16)).wrapping_mul(0x7feb_352d);
    hash = (hash ^ (hash >> 15)).wrapping_mul(0x846c_a68b);
    hash ^= hash >> 16;
    0.25 + 0.75 * (hash & 0xffff) as f32 / 65536.0
}

/// Let the vertex shader fade each blade at the same threshold used to trim the meshes.
fn thresholds() -> Image {
    let values = (0..CELLS).flat_map(|z| (0..CELLS).map(move |x| vanishing(IVec2::new(x, z))));
    Image::new(
        Extent3d {
            width: CELLS as u32,
            height: CELLS as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        values.flat_map(f32::to_ne_bytes).collect(),
        TextureFormat::R32Float,
        RenderAssetUsages::RENDER_WORLD,
    )
}

/// The same footprint shades the ground and presses down nearby blades.
#[derive(Clone, Copy, Default, PartialEq, ShaderType)]
struct Imprint {
    center: Vec2,
    inverse_radius_squared: f32,
    strength: f32,
}

impl Imprint {
    fn new(pose: &Transform, ball_radius: Option<f32>) -> Option<Self> {
        let (bottom, radius) = match ball_radius {
            Some(r) => (pose.translation - Vec3::Y * r, 1.8 * r),
            // The sole is forward of the ankle. See the foot box in k1_robot.xml.
            None => (pose.transform_point(Vec3::new(0.026, -0.038, 0.0)), 0.16),
        };
        let strength = 1.0 - (bottom.y / radius).clamp(0.0, 1.0);
        (strength > 0.0).then_some(Self {
            center: bottom.xz(),
            inverse_radius_squared: 1.0 / (radius * radius),
            strength: strength * strength,
        })
    }
}

#[derive(Resource)]
pub(super) struct Lawn {
    ground: Handle<TurfMaterial>,
    blades: Handle<TurfMaterial>,
    /// For the finest level and the others, in falling density.
    meshes: [[Handle<Mesh>; DENSITIES.len()]; 2],
    /// The part of the ground with grass.
    pitch: Rect,
    patches: HashMap<Patch, (Entity, usize)>,
    ball_radius: f32,
}

pub struct TurfPlugin;

impl Plugin for TurfPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "turf.wesl");
        app.add_plugins(MaterialPlugin::<TurfMaterial>::default())
            .add_systems(crate::MatchStart, spawn)
            .add_systems(
                PostUpdate,
                (grow, press)
                    .run_if(resource_exists::<crate::team::Team>)
                    // The interface moves the camera.
                    .after(EguiPostUpdateSet::EndPass)
                    .before(TransformSystems::Propagate),
            );
    }
}

fn spawn(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<TurfMaterial>>,
    assets: Res<ObjectVisualAssets>,
    team: Res<Team>,
) {
    let field = &team.configuration().field.dimensions;
    let material = TurfMaterial {
        base: StandardMaterial {
            // Drawn after opaque meshes, so parts below the stands cost nothing.
            alpha_mode: AlphaMode::Mask(0.0),
            base_color: stadium::BACKGROUND,
            ..default()
        },
        extension: TurfExtension {
            turf: field.into(),
            grass: assets.grass.clone(),
            thresholds: images.add(thresholds()),
        },
    };
    let half = stadium::ground_half_extent(field);
    let mut ground = Plane3d::default()
        .mesh()
        .size(half.x * 2.0, half.y * 2.0)
        .build();
    ground.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, -1.0]; 4]);
    let plane = meshes.add(ground);
    let ground = materials.add(material.clone());
    commands.spawn((
        Mesh3d(plane),
        MeshMaterial3d(ground.clone()),
        NotShadowCaster,
    ));
    let blades = materials.add(TurfMaterial {
        base: StandardMaterial {
            cull_mode: None,
            base_color: stadium::BACKGROUND,
            ..default()
        },
        ..material
    });
    commands.insert_resource(Lawn {
        ground,
        blades,
        meshes: [true, false]
            .map(|finest| DENSITIES.map(|density| meshes.add(blade_mesh(finest, density)))),
        pitch: Rect::from_center_half_size(
            Vec2::ZERO,
            stadium::pitch_half_extent(field) + stadium::APRON,
        ),
        patches: default(),
        ball_radius: field.ball_radius,
    });
}

/// The blades of a patch at the finest spacing, scaled up for the other levels.
/// UV holds the position across the blade and the height along it.
fn blade_mesh(finest: bool, density: f32) -> Mesh {
    let mut blades = MeshParts::default();
    for x in 0..CELLS {
        for z in 0..CELLS {
            let cell = IVec2::new(x, z);
            // Coarser levels share the blades in every other row and column.
            let shared = (x | z) % 2 == 0;
            if !shared && vanishing(cell) > density {
                continue;
            }
            // Only blades that never leave the foreground can be curved.
            let outline: &[[f32; 2]] = if finest && !shared && (x + 2 * z) % 5 < 2 {
                blades.triangles([0, 1, 2, 2, 1, 3, 2, 3, 4]);
                &[[-1., 0.], [1., 0.], [-0.8, 0.62], [0.8, 0.62], [0., 1.]]
            } else {
                blades.triangles([0, 1, 2]);
                &[[-1., 0.], [1., 0.], [0., 1.]]
            };
            let root = cell.as_vec2() * SPACING;
            blades.positions.extend(std::iter::repeat_n(
                Vec3::new(root.x, 0.0, root.y),
                outline.len(),
            ));
            blades.uvs.extend(outline.iter().map(|&uv| Vec2::from(uv)));
        }
    }
    blades.normals = vec![Vec3::Y; blades.positions.len()];
    blades.finish()
}

const TILE_SIZE: usize = 1024;

/// A tile combed along +Z. Red holds brightness, green and alpha the local slope
/// across and along each blade, blue the larger tufts.
fn grass_tile() -> Vec<Vec4> {
    const BLADES: u32 = 58_000;
    let mut random = Random(7);
    let wrap = |value: f32| (value.rem_euclid(1.0) * TILE_SIZE as f32) as usize % TILE_SIZE;
    let mut texels = vec![Vec4::new(0.16, 0.5, 0.0, 0.5); TILE_SIZE * TILE_SIZE];

    // Later blades lie on top and catch more light.
    for blade in 0..BLADES {
        let layer = blade as f32 / BLADES as f32;
        let root = Vec2::new(random.next(), random.next());
        // Mowing combs most of them along the stripes.
        let angle = std::f32::consts::FRAC_PI_2 + 3.2 * (random.next() - 0.5);
        let direction = Vec2::from_angle(angle);
        let along = direction * (0.012 + 0.016 * random.next());
        let brightness = (0.3 + 0.7 * layer) * (0.7 + 0.6 * random.next());
        for step in 0..32u8 {
            let t = f32::from(step) / 31.0;
            let half_width = 0.0015 * (1.0 - t * t * 0.9);
            for side in -2..=2i8 {
                let across = f32::from(side) / 2.0;
                let offset = direction.perp() * half_width * across;
                let slope = direction.perp() * (0.35 * across) + direction * (0.5 - t) * 0.5;
                let point = root + along * t + offset;
                texels[wrap(point.y) * TILE_SIZE + wrap(point.x)] = Vec4::new(
                    brightness * (0.45 + 0.55 * t),
                    slope.x + 0.5,
                    0.0,
                    slope.y + 0.5,
                );
            }
        }
    }
    for cells in [8, 16, 32, 64, 128, 256, 512] {
        let lattice: Vec<f32> = (0..cells * cells).map(|_| random.next() - 0.5).collect();
        let at = |x: usize, y: usize| lattice[y % cells * cells + x % cells];
        let step = TILE_SIZE / cells;
        for (index, texel) in texels.iter_mut().enumerate() {
            let (x, y) = (index % TILE_SIZE, index / TILE_SIZE);
            let ease = |t: f32| t * t * (3.0 - 2.0 * t);
            let [u, v] = [x, y].map(|value| ease((value % step) as f32 / step as f32));
            let (x, y) = (x / step, y / step);
            texel.z += at(x, y)
                .lerp(at(x + 1, y), u)
                .lerp(at(x, y + 1).lerp(at(x + 1, y + 1), u), v);
        }
    }
    let mean = texels.iter().sum::<Vec4>() / texels.len() as f32;
    for texel in &mut texels {
        *texel = Vec4::new(
            texel.x * 0.4 / mean.x,
            texel.y - mean.y + 0.5,
            (texel.z - mean.z) * 0.33 + 0.5,
            texel.w - mean.w + 0.5,
        );
    }

    texels
}

/// Average each 2×2 block in all four channels before quantizing the next level.
pub(super) fn grass_texture() -> Image {
    let mut texels = grass_tile();
    let mut data = Vec::with_capacity(TILE_SIZE * TILE_SIZE * 6);
    let mut size = TILE_SIZE;
    loop {
        data.extend(
            texels
                .iter()
                .flat_map(|texel| texel.to_array())
                .map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8),
        );
        if size == 1 {
            break;
        }
        let half = size / 2;
        texels = (0..half * half)
            .map(|index| {
                let corner = index / half * 2 * size + index % half * 2;
                (texels[corner]
                    + texels[corner + 1]
                    + texels[corner + size]
                    + texels[corner + size + 1])
                    / 4.0
            })
            .collect();
        size = half;
    }
    let mut image = Image::new_uninit(
        Extent3d {
            width: TILE_SIZE as u32,
            height: TILE_SIZE as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = TILE_SIZE.ilog2() + 1;
    image.data = Some(data);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        anisotropy_clamp: 8,
        ..ImageSamplerDescriptor::linear()
    });
    image
}

/// Choose the patches of grass for this view.
fn grow(
    mut commands: Commands,
    camera: Single<&Transform, With<Camera3d>>,
    mut lawn: ResMut<Lawn>,
    graphics: Res<Graphics>,
    mut previous: Local<Option<Vec3>>,
    mut wanted: Local<HashMap<Patch, usize>>,
) {
    let eye = (graphics.quality == Quality::Full).then_some(camera.translation);
    if *previous == eye && !lawn.is_added() {
        return;
    }
    *previous = eye;
    if let Some(eye) = eye {
        Patch::cover(lawn.pitch, eye, &mut wanted);
    }

    // Keep unchanged patches in place and reuse the others as the camera moves.
    let lawn = &mut *lawn;
    let mesh = |patch: Patch, step: usize| {
        let coarse = usize::from(patch.level > 0);
        Mesh3d(lawn.meshes[coarse][step].clone())
    };
    let mut unused = Vec::new();
    lawn.patches.retain(|&patch, (entity, current)| {
        let Some(step) = wanted.remove(&patch) else {
            unused.push(*entity);
            return false;
        };
        if *current != step {
            commands.entity(*entity).insert(mesh(patch, step));
            *current = step;
        }
        true
    });

    // Include tips and jittered roots, which the vertex shader displaces.
    let bounds = Aabb::from_min_max(
        Vec3::splat(-0.06),
        Vec3::new(PATCH_SIDE, 0.0, PATCH_SIDE) + 0.06,
    );
    for (patch, step) in wanted.drain() {
        let mesh = mesh(patch, step);
        let corner = patch.rect().min;
        let transform =
            Transform::from_xyz(corner.x, 0.0, corner.y).with_scale(Vec3::splat(patch.scale()));
        let entity = if let Some(entity) = unused.pop() {
            commands.entity(entity).insert((mesh, transform));
            entity
        } else {
            let material = MeshMaterial3d(lawn.blades.clone());
            let bundle = (material, bounds, NoAutoAabb, NotShadowCaster);
            commands.spawn((mesh, transform, bundle)).id()
        };
        lawn.patches.insert(patch, (entity, step));
    }
    for entity in unused {
        commands.entity(entity).despawn();
    }
}

/// Press the grass down where robots and balls touch it.
#[allow(clippy::type_complexity)]
fn press(
    camera: Single<&Transform, With<Camera3d>>,
    contacts: Query<(&Transform, Has<Ball>, &Visibility), Or<(With<Ball>, With<RobotFoot>)>>,
    lawn: Res<Lawn>,
    graphics: Res<Graphics>,
    mut materials: ResMut<Assets<TurfMaterial>>,
    time: Res<Time>,
) {
    let eye = camera.translation;
    let full = graphics.quality == Quality::Full;
    // Live contacts cast shadows even beyond the range where blades bend.
    let mut pressed = [Imprint::default(); MAX_PRESSED];
    let mut contact_count = 0;
    let live = contacts
        .iter()
        .filter(|(_, _, visibility)| **visibility != Visibility::Hidden)
        .filter_map(|(pose, ball, _)| Imprint::new(pose, ball.then_some(lawn.ball_radius)));
    for (slot, imprint) in pressed.iter_mut().zip(live) {
        *slot = imprint;
        contact_count += 1;
    }

    // Old imprints bend blades for up to two seconds but never cast a shadow.
    if full
        && eye.y < PRESS_RADIUS
        && let Some(ground) = materials.get(&lawn.ground)
    {
        let (current, history) = pressed.split_at_mut(contact_count as usize);
        let recovery = time.delta_secs() * 0.5;
        let recovering = ground.extension.turf.pressed.iter().filter(|old| {
            old.strength > recovery
                && old.center.distance(eye.xz()) < PRESS_RADIUS + 0.2
                && current
                    .iter()
                    .all(|fresh| fresh.center.distance(old.center) > 0.06)
        });
        for (slot, old) in history.iter_mut().zip(recovering) {
            *slot = *old;
            slot.strength -= recovery;
        }
    }
    // Touching a material uploads it again, so leave it alone while nothing moves.
    for handle in std::iter::once(&lawn.ground).chain(full.then_some(&lawn.blades)) {
        let changed = materials.get(handle).is_some_and(|material| {
            let turf = &material.extension.turf;
            turf.pressed != pressed || turf.contact_count != contact_count
        });
        if (changed || graphics.is_changed())
            && let Some(mut material) = materials.get_mut(handle)
        {
            let turf = &mut material.extension.turf;
            turf.blades.x = if full { SPACING } else { 0.0 };
            turf.bowl.w = f32::from(!graphics.stadium);
            turf.pressed = pressed;
            turf.contact_count = contact_count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PITCH: Rect = Rect {
        min: Vec2::new(-8.0, -6.0),
        max: Vec2::new(8.0, 6.0),
    };

    /// Blades shrink to nothing before their patch or its mesh leaves them out, so nothing pops.
    #[test]
    fn every_blade_in_sight_belongs_to_exactly_one_patch() {
        for eye in [
            Vec3::new(0.0, 0.05, 0.0),
            Vec3::new(-3.2, 0.3, 1.6),
            Vec3::new(1.0, 1.7, -4.0),
            Vec3::new(0.0, 6.0, 12.0),
            Vec3::new(0.0, 25.0, 0.1),
        ] {
            let mut patches = HashMap::default();
            Patch::cover(PITCH, eye, &mut patches);
            let mut random = Random(7);
            for level in 0..LEVELS {
                let scale = f32::from(1u8 << level);
                let spacing = SPACING * scale;
                for i in 0..10_000 {
                    // Sample every level independently. At least one coordinate must
                    // be odd before scaling, except on the coarsest grid.
                    let sample = 2.0 * Vec2::new(random.next(), random.next()) - 1.0;
                    let mut cell = (sample * (PITCH.max / spacing - 1.0)).as_ivec2();
                    if level < LEVELS - 1 {
                        cell[i % 2] |= 1;
                    }
                    let root = cell.as_vec2() * spacing;
                    let limit = vanishing(cell & (CELLS - 1));
                    // Bound the density even if jitter moves the blade towards the eye.
                    let jitter = 0.65 * 2.0f32.sqrt() * spacing;
                    let range = (root.extend(0.0).distance(eye.xzy()) - jitter).max(eye.y);
                    let density = density(range, eye.y) * scale.powi(2);

                    let grid = cell << u32::from(level);
                    let mut owners = (0..LEVELS).filter_map(|level| {
                        let index = grid >> (u32::from(level) + CELLS.ilog2());
                        patches
                            .get(&Patch { level, index })
                            .map(|&step| (level, step))
                    });
                    let (owner, step) = owners.next().expect("uncovered blade");
                    assert!(owners.next().is_none(), "overlapping patches at {root}");
                    let drawn = owner < level || owner == level && limit <= DENSITIES[step];
                    assert!(
                        drawn || density <= limit,
                        "level {level} blade at {root} seen from {eye} is missing"
                    );
                }
            }
        }
    }

    fn lawn() -> (App, Entity, Handle<TurfMaterial>) {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Assets<Mesh>>()
            .add_systems(Update, (grow, press));
        let mut materials = Assets::<TurfMaterial>::default();
        let material = TurfMaterial {
            base: default(),
            extension: TurfExtension {
                turf: Turf::from(&FieldDimensions::SPL_2025),
                grass: default(),
                thresholds: default(),
            },
        };
        let ground = materials.add(material.clone());
        app.insert_resource(Lawn {
            ground: ground.clone(),
            blades: materials.add(material),
            meshes: default(),
            pitch: PITCH,
            patches: default(),
            ball_radius: 0.11,
        });
        app.insert_resource(materials);
        let camera = app.world_mut().spawn(Camera3d::default()).id();
        (app, camera, ground)
    }

    #[test]
    fn grass_covers_the_pitch_at_full_quality_only() {
        let (mut app, camera, ground) = lawn();
        let mut patches = |quality, stadium, x| {
            app.insert_resource(Graphics { quality, stadium });
            app.world_mut()
                .entity_mut(camera)
                .insert(Transform::from_xyz(x, 0.3, 0.0));
            app.update();
            let world = app.world_mut();
            let drawn = world
                .query::<&MeshMaterial3d<TurfMaterial>>()
                .iter(world)
                .count();
            assert_eq!(drawn, world.resource::<Lawn>().patches.len());
            let materials = world.resource::<Assets<TurfMaterial>>();
            let turf = &materials.get(&ground).unwrap().extension.turf;
            assert_eq!(turf.blades.x > 0.0, quality == Quality::Full);
            assert_eq!(turf.bowl.w != 0.0, !stadium);
            drawn
        };
        assert!(patches(Quality::Full, true, 1.0) > 0);
        assert!(patches(Quality::Full, false, 7.5) > 0);
        assert_eq!(patches(Quality::Reduced, false, 7.5), 0);
        assert_eq!(patches(Quality::Reduced, true, 7.5), 0);
        assert!(patches(Quality::Full, true, 7.5) > 0);
    }

    #[test]
    fn shadows_follow_contacts_at_any_camera_distance_and_skip_recovering_grass() {
        let (mut app, camera, ground) = lawn();
        let ball = app
            .world_mut()
            .spawn((
                Ball,
                Transform::from_xyz(0.0, 0.11, 0.0),
                Visibility::Inherited,
            ))
            .id();
        let foot = app
            .world_mut()
            .spawn((
                RobotFoot,
                Transform::from_xyz(0.5, 0.038, 0.0),
                Visibility::Visible,
            ))
            .id();
        for (quality, height) in [
            (Quality::Reduced, 12.0),
            (Quality::Full, 12.0),
            (Quality::Full, 0.5),
        ] {
            app.insert_resource(Graphics {
                quality,
                stadium: false,
            });
            app.world_mut()
                .entity_mut(camera)
                .insert(Transform::from_xyz(0.0, height, 0.0));
            app.update();
            let materials = app.world().resource::<Assets<TurfMaterial>>();
            let turf = &materials.get(&ground).unwrap().extension.turf;
            assert_eq!(turf.contact_count, 2);
            assert!(
                turf.pressed[..2]
                    .iter()
                    .all(|imprint| imprint.strength == 1.0)
            );
        }

        app.world_mut()
            .entity_mut(ball)
            .insert(Transform::from_xyz(0.0, 0.8, 0.0));
        app.world_mut().entity_mut(foot).insert(Visibility::Hidden);
        app.update();
        let materials = app.world().resource::<Assets<TurfMaterial>>();
        let turf = &materials.get(&ground).unwrap().extension.turf;
        assert_eq!(turf.contact_count, 0);
        assert!(
            turf.pressed[..2]
                .iter()
                .all(|imprint| imprint.strength > 0.0)
        );
    }

    #[test]
    fn the_shader_uses_the_same_grid() {
        let shader = include_str!("turf.wesl");
        for constant in [
            format!("COARSEST_LEVEL: u32 = {};", LEVELS - 1),
            format!("MAX_PRESSED: u32 = {MAX_PRESSED}u;"),
            format!("PRESS_RADIUS: f32 = {PRESS_RADIUS:?};"),
        ] {
            assert!(shader.contains(&format!("const {constant}")), "{constant}");
        }
    }

    #[test]
    fn stripes_end_at_the_field_lines() {
        for (length, penalty_area, goal_area) in
            [(22.0, 3.5, 1.0), (14.0, 3.0, 1.0), (8.98, 1.66, 0.61)]
        {
            let field = FieldDimensions {
                length,
                penalty_area_length: penalty_area,
                goal_box_area_length: goal_area,
                ..FieldDimensions::SPL_2025
            };
            let edges = stripe_edges(&field);
            let goal_line = length / 2.0;
            for line in [
                0.0,
                goal_line - penalty_area,
                goal_line - goal_area,
                goal_line,
            ] {
                assert!(edges.iter().any(|edge| (edge - line).abs() < 1e-4));
            }
            assert!(edges.windows(2).all(|edge| edge[1] - edge[0] > 0.5));
        }
    }
}
