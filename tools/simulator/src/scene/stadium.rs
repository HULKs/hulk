//! The venue: a compact football ground at dusk. Its ranks run around the pitch in a closed
//! bowl below one roof, with a crowd in team colors, floodlights and LED boards. The bowl
//! consists of blocks; each is one vertex-colored mesh.
use bevy::{
    asset::{RenderAssetUsages, embedded_asset},
    core_pipeline::tonemapping::Tonemapping,
    image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor},
    light::{
        CascadeShadowConfig, CascadeShadowConfigBuilder, Cascades, DirectionalLightShadowMap,
        NotShadowCaster, NotShadowReceiver, ShadowFilteringMethod, SimulationLightSystems,
        cascade::Cascade,
    },
    prelude::*,
    render::{
        render_resource::{AsBindGroup, Extent3d, TextureDimension, TextureFormat},
        view::{ColorGrading, ColorGradingGlobal},
    },
    shader::{ShaderRef, load_shader_library},
};
use mujoco_rs::prelude::{MjSpec, MjtGeomBase, SpecItem};
use types::field_dimensions::FieldDimensions;

use super::{
    StadiumPart,
    crowd::{Crowd, CrowdPlugin, Fans, Random, StandMaterial},
    led,
    mesh::MeshParts,
};
use crate::{bevy_mujoco::MjcfObject, team::Team};

#[derive(Asset, AsBindGroup, TypePath, Clone)]
struct SkyMaterial {
    #[uniform(0)]
    sun: Vec4,
}

impl Material for SkyMaterial {
    fn fragment_shader() -> ShaderRef {
        "embedded://simulator/scene/sky.wesl".into()
    }
    /// Drawn after opaque meshes, so only the visible part costs anything.
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Mask(0.0)
    }
}

/// Match the camera clear color to the unlit ground outside the field.
pub(super) const BACKGROUND: Color = Color::srgb_u8(25, 30, 37);

/// Clear ground between the pitch with its border and the front of the bowl.
pub const APRON: f32 = 2.2;
/// Radius of the bowl's front in the corners.
pub const CORNER: f32 = 3.2;
const ROWS: u32 = 10;
/// Height and depth of one row.
const ROW: Vec2 = Vec2::new(0.42, 0.78);
const SEAT: f32 = 0.52;
const AISLE: f32 = 0.8;
/// Height of the first row above the pitch.
const FRONT: f32 = 0.7;
/// Height of the wall with the advertising ribbon, below its rail.
const WALL: f32 = FRONT + 0.5;
/// Height of the roof at the back wall.
const ROOF: f32 = 7.4;
/// Lower and upper edge of the LED ribbon on the front wall.
const RIBBON: Vec2 = Vec2::new(0.17, 0.77);
const SCREEN: Vec2 = Vec2::new(5.0, 1.3);
/// The bowl's shadow would cover the whole pitch, and no other shadow reaches it.
const NO_SHADOWS: (NotShadowCaster, NotShadowReceiver) = (NotShadowCaster, NotShadowReceiver);

pub struct StadiumPlugin;

impl Plugin for StadiumPlugin {
    fn build(&self, app: &mut App) {
        load_shader_library!(app, "noise.wesl");
        embedded_asset!(app, "sky.wesl");
        app.add_plugins((MaterialPlugin::<SkyMaterial>::default(), CrowdPlugin))
            .add_systems(crate::MatchStart, (spawn_sky, spawn))
            .add_systems(
                Update,
                update_scoreboard.run_if(resource_exists::<crate::team::Team>),
            )
            .add_systems(
                PostUpdate,
                fit_shadows
                    .run_if(resource_exists::<crate::team::Team>)
                    .after(SimulationLightSystems::UpdateDirectionalLightCascades)
                    .before(SimulationLightSystems::UpdateLightFrusta),
            );
    }
}

/// Half extents of the pitch including its border strip.
pub fn pitch_half_extent(field: &FieldDimensions) -> Vec2 {
    Vec2::new(field.length, field.width) / 2.0 + field.border_strip_width
}

/// The ground reaches far beyond the stands, where haze covers its edge.
pub fn ground_half_extent(field: &FieldDimensions) -> Vec2 {
    pitch_half_extent(field) + 150.0
}

/// Light and look of the scene, applied to the match camera.
pub fn camera_look(images: &mut Assets<Image>) -> impl Bundle {
    (
        Camera {
            clear_color: ClearColorConfig::Custom(BACKGROUND),
            ..default()
        },
        Tonemapping::AcesFitted,
        // Keep the midtones rich without losing detail in the dark robot shells.
        ColorGrading {
            global: ColorGradingGlobal {
                exposure: -0.2,
                post_saturation: 1.1,
                ..default()
            },
            ..default()
        },
        // Cool skylight, neutral spill from the stands and a little green
        // bounce from the pitch. Keep the floodlights dominant on the grass.
        EnvironmentMapLight::hemispherical_gradient(
            images,
            Color::linear_rgb(0.72, 0.84, 1.0),
            Color::linear_rgb(0.53, 0.55, 0.59),
            Color::linear_rgb(0.12, 0.20, 0.09),
        )
        .with_intensity(1050.0),
        // Set by `apply_graphics`.
        ShadowFilteringMethod::default(),
    )
}

/// Approximate the wide beams as parallel rays. One bank casts a detailed
/// shadow. The other three fill it in without drawing the pitch four times.
fn floodlight(head: Transform) -> impl Bundle {
    let key = head.translation.x < 0.0 && head.translation.z > 0.0;
    // Keep the pitch equally bright on larger fields with shallower light angles.
    let lux_on_pitch = if key { 3300.0 } else { 600.0 };
    (
        DirectionalLight {
            color: if key {
                Color::linear_rgb(1.0, 0.92, 0.80)
            } else {
                Color::linear_rgb(0.90, 0.95, 1.0)
            },
            illuminance: lux_on_pitch / head.forward().y.abs(),
            shadow_maps_enabled: key,
            // The default two-centimetre offset detaches small objects from the turf.
            shadow_depth_bias: 0.002,
            shadow_normal_bias: 1.0,
            ..default()
        },
        CascadeShadowConfigBuilder {
            num_cascades: 1,
            ..default()
        }
        .build(),
        head,
    )
}

/// Fit the shadow map to the pitch instead of the camera's view. Its texels stay a few
/// millimeters small and never move, so the shadows neither look blocky nor crawl.
fn fit_shadows(
    team: Res<Team>,
    map: Res<DirectionalLightShadowMap>,
    camera: Single<&Transform, With<Camera3d>>,
    mut lights: Query<(&GlobalTransform, &mut CascadeShadowConfig, &mut Cascades)>,
) {
    // Taller than every goal.
    const HEIGHT: f32 = 2.2;
    let half = pitch_half_extent(&team.configuration().field.dimensions) + APRON;
    let reach = camera.translation.length() + half.length();
    for (transform, mut config, mut cascades) in &mut lights {
        if config.bounds != [reach] {
            config.bounds = vec![reach];
        }
        let world_from_light = Mat4::from_quat(transform.rotation());
        let light_from_world = world_from_light.transpose();
        let (mut min, mut max) = (Vec3::MAX, Vec3::MIN);
        for corner in 0..8u8 {
            let sign = |bit: u8| if corner >> bit & 1 == 0 { -1.0 } else { 1.0 };
            let height = if corner >> 2 == 0 { 0.0 } else { HEIGHT };
            let point = Vec3::new(half.x * sign(0), height, half.y * sign(1));
            let point = light_from_world.transform_point3(point);
            (min, max) = (min.min(point), max.max(point));
        }
        // Bevy's shadow maps have reversed depth: 1 at the side of the light.
        let center = ((min + max) / 2.0).with_z(max.z);
        let size = max - min;
        let world_from_cascade = world_from_light * Mat4::from_translation(center);
        let clip_from_cascade = Mat4::from_translation(Vec3::Z)
            * Mat4::from_scale(Vec3::new(2.0 / size.x, 2.0 / size.y, 1.0 / size.z));
        for cascade in cascades.cascades.values_mut().flatten() {
            *cascade = Cascade {
                world_from_cascade,
                clip_from_cascade,
                clip_from_world: clip_from_cascade
                    * Mat4::from_translation(-center)
                    * light_from_world,
                texel_size: size.x.max(size.y) / map.size as f32,
            };
        }
    }
}

#[derive(Resource)]
pub(super) struct Scoreboard {
    image: Handle<Image>,
    shown: [String; 2],
}

fn spawn_sky(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<SkyMaterial>>,
) {
    commands.spawn((
        StadiumPart::Scenery,
        Mesh3d(meshes.add(Sphere::new(800.0).mesh().uv(24, 12))),
        MeshMaterial3d(materials.add(SkyMaterial {
            sun: Vec3::new(-0.80, 0.50, 0.30).normalize().extend(0.0),
        })),
        // Seen from inside.
        Transform::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
        NO_SHADOWS,
    ));
}

fn spawn(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut stands: ResMut<Assets<StandMaterial>>,
    fans: Res<Fans>,
    team: Res<Team>,
) {
    let field = &team.configuration().field.dimensions;
    let half = pitch_half_extent(field);
    let material = stands.add(StandMaterial {
        base: StandardMaterial {
            perceptual_roughness: 0.8,
            reflectance: 0.25,
            ..default()
        },
        extension: Crowd {
            cheer: Vec4::ZERO,
            // The edge of the roof hangs into the space in front of the wall.
            bowl: (half + APRON - 0.45).extend(CORNER - 0.45).extend(0.0),
        },
    });
    let screen = images.add(led_image(led::SCOREBOARD));
    let screen_material = materials.add(led_material(screen.clone()));
    let screen_mesh = meshes.add(Rectangle::from_size(SCREEN));
    commands.insert_resource(Scoreboard {
        image: screen,
        shown: default(),
    });
    let mut banner = led_image(led::BANNER);
    led::draw_banner(banner.data.as_mut().unwrap());
    let banner = materials.add(led_material(images.add(banner)));

    commands.spawn(barrier(field));
    let blocks = blocks(half);
    // One LED spans about 5 cm. The banner closes seamlessly around the bowl.
    let around: f32 = blocks.iter().map(|posts| length(posts)).sum();
    let period = around / (around / (led::BANNER.x as f32 * 0.05)).round();
    let (mut random, mut ribbon_start) = (Random(1), 0.0);
    for posts in blocks {
        let (mut builder, mut extras) = (Builder::default(), Builder::default());
        builder.ranks(&mut extras, &posts, half.x, &fans, &mut random);
        let middle = posts[posts.len() / 2];
        let mut block = commands.spawn((
            StadiumPart::Scenery,
            Transform::default(),
            MeshMaterial3d(material.clone()),
            NO_SHADOWS,
        ));
        block.with_child((
            StadiumPart::ExtraFans,
            Mesh3d(meshes.add(extras.mesh.finish())),
            MeshMaterial3d(material.clone()),
            NO_SHADOWS,
        ));
        block.with_child((
            Mesh3d(meshes.add(ribbon(&posts, &mut ribbon_start, period))),
            MeshMaterial3d(banner.clone()),
            NO_SHADOWS,
        ));
        // A video board and a floodlight in the middle of every corner.
        if middle.outward.x != 0.0 && middle.outward.y != 0.0 {
            let board = Transform::from_translation(middle.at(0.3, ROOF - 1.0))
                .with_rotation(Post::facing(middle.outward) * Quat::from_rotation_x(0.12));
            builder.shell = true;
            builder.screen_frame(board);
            let head = Transform::from_translation(middle.at(1.6, ROOF + 3.2))
                .looking_at(Vec3::ZERO, Vec3::Y);
            builder.floodlight(middle, head);
            block.with_child((
                Mesh3d(screen_mesh.clone()),
                MeshMaterial3d(screen_material.clone()),
                board,
                NO_SHADOWS,
            ));
            // Hiding the stands also hides the lamp meshes, leaving the lights on.
            block.commands().spawn(floodlight(head));
        }
        block.insert(Mesh3d(meshes.add(builder.mesh.finish())));
    }
}

/// A point on the front of the bowl, seen from above, and the direction in which it rises.
#[derive(Clone, Copy)]
struct Post {
    front: Vec2,
    outward: Vec2,
    /// An aisle runs up the ranks from here.
    aisle: bool,
}

impl Post {
    fn at(self, depth: f32, height: f32) -> Vec3 {
        let point = self.front + self.outward * depth;
        Vec3::new(point.x, height, point.y)
    }

    /// Turns +Z towards the pitch.
    fn facing(outward: Vec2) -> Quat {
        Quat::from_rotation_y((-outward.x).atan2(-outward.y))
    }
}

/// Follow the rounded front of the bowl clockwise: every side, then the corner after it.
fn blocks(half: Vec2) -> [Vec<Post>; 8] {
    let edge = half + APRON;
    std::array::from_fn(|index| {
        let outward = [Vec2::NEG_Y, Vec2::X, Vec2::Y, Vec2::NEG_X][index / 2];
        let along = outward.perp();
        let straight = (edge * along.abs()).element_sum() - CORNER;
        let front = outward * (edge * outward.abs()).element_sum();
        if index % 2 == 0 {
            let count = (straight / 3.0).round().max(1.0);
            let post = |step: u8| Post {
                front: front + along * straight * (f32::from(step) / count * 2.0 - 1.0),
                outward,
                aisle: true,
            };
            return (0..=count as u8).map(post).collect();
        }
        let center = front + along * straight - outward * CORNER;
        let turn = |step: u8| {
            let angle = f32::from(step) / 6.0 * std::f32::consts::FRAC_PI_2;
            let outward = outward * angle.cos() + along * angle.sin();
            Post {
                front: center + outward * CORNER,
                outward,
                aisle: step.is_multiple_of(3),
            }
        };
        (0..=6).map(turn).collect()
    })
}

fn length(posts: &[Post]) -> f32 {
    posts
        .windows(2)
        .map(|pair| pair[0].front.distance(pair[1].front))
        .sum()
}

/// The wall around the pitch, which stops balls and robots.
pub(crate) fn barrier(field: &FieldDimensions) -> MjcfObject {
    let half = pitch_half_extent(field);
    MjcfObject::from_factory(move || Ok(barrier_spec(half)), "barrier")
}

fn barrier_spec(half: Vec2) -> MjSpec {
    // The kerb and the rail stand out a little from the wall.
    const FACE: f32 = -0.05;
    const THICKNESS: f32 = 0.5;
    let mut spec = MjSpec::new();
    let barrier = spec.world_body_mut().add_body().with_name("barrier");
    for posts in blocks(half) {
        // One body for all of them would enclose the pitch, so that MuJoCo had to look for
        // contacts with every robot in every step.
        let body = barrier.add_body();
        let last = posts.len() - 1;
        // Sides are straight from end to end.
        let step = if posts[0].outward == posts[last].outward {
            last
        } else {
            1
        };
        for index in (0..last).step_by(step) {
            let [a, b] = [posts[index], posts[index + step]];
            let outward = (a.outward + b.outward).normalize();
            let height = WALL + 0.05;
            let center = (a.front + b.front) / 2.0 + outward * (FACE + THICKNESS / 2.0);
            // MuJoCo's Y axis points the other way than Bevy's Z axis.
            let turn = f64::from((-outward.y).atan2(outward.x)) / 2.0;
            body.add_geom()
                .with_type(MjtGeomBase::mjGEOM_BOX)
                .with_size(
                    [THICKNESS, a.front.distance(b.front), height]
                        .map(|side| f64::from(side) / 2.0),
                )
                .with_pos([center.x, -center.y, height / 2.0].map(f64::from))
                .with_quat([turn.cos(), 0.0, 0.0, turn.sin()])
                // Use the wall's contact settings even when a location overrides the ball's.
                .with_priority(2)
                .with_condim(6)
                .with_solref([0.02, 0.6]);
        }
    }
    spec
}

/// The part of the advertising ribbon on one block. It continues after `start` meters and
/// repeats after `period` meters.
fn ribbon(posts: &[Post], start: &mut f32, period: f32) -> Mesh {
    let mut ribbon = MeshParts::default();
    for pair in posts.windows(2) {
        ribbon.triangles([0, 2, 3, 0, 3, 1]);
        let length = pair[0].front.distance(pair[1].front);
        for (post, u) in [(pair[0], *start), (pair[1], *start + length)] {
            for (height, v) in [(RIBBON.x, 1.0), (RIBBON.y, 0.0)] {
                ribbon.positions.push(post.at(-0.02, height));
                ribbon
                    .normals
                    .push(Vec3::new(-post.outward.x, 0.0, -post.outward.y));
                ribbon.uvs.push(Vec2::new(u / period, v));
            }
        }
        *start += length;
    }
    ribbon.finish()
}

fn led_image(size: UVec2) -> Image {
    let mut image = Image::new_fill(
        Extent3d {
            width: size.x,
            height: size.y,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        &led::OFF,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        ..ImageSamplerDescriptor::nearest()
    });
    image
}

fn led_material(image: Handle<Image>) -> StandardMaterial {
    StandardMaterial {
        base_color: Color::linear_rgb(1.6, 1.6, 1.6),
        base_color_texture: Some(image),
        unlit: true,
        fog_enabled: false,
        ..default()
    }
}

fn update_scoreboard(
    mut scoreboard: ResMut<Scoreboard>,
    mut images: ResMut<Assets<Image>>,
    team: Res<Team>,
) {
    let lines = team.referee().map_or_else(
        || ["HULKS".into(), "HAMBURG".into()],
        |referee| referee.scoreboard(),
    );
    if scoreboard.shown == lines {
        return;
    }
    if let Some(mut image) = images.get_mut(&scoreboard.image)
        && let Some(pixels) = image.data.as_mut()
    {
        led::draw_scoreboard(pixels, &lines);
    }
    scoreboard.shown = lines;
}

/// Collects flat-shaded, vertex-colored boxes.
#[derive(Default)]
pub(super) struct Builder {
    pub mesh: MeshParts,
    /// Boxes and bands belong to the shell around the ranks: back wall, roof and what it carries.
    shell: bool,
}

impl Builder {
    fn quad(&mut self, corners: [Vec3; 4], normal: Vec3, color: LinearRgba) {
        self.mesh.triangles([0, 1, 2, 0, 2, 3]);
        self.mesh.positions.extend(corners);
        self.mesh.normals.extend([normal; 4]);
        self.mesh.colors.extend([color.to_vec4(); 4]);
        let tag = Vec2::splat(if self.shell { -2.0 } else { -1.0 });
        self.mesh.uvs.extend([tag; 4]);
    }

    fn cuboid(&mut self, transform: Transform, size: Vec3, color: impl Into<LinearRgba>) {
        let (half, color) = (size / 2.0, color.into());
        for (normal, u, v) in [
            (Vec3::X, Vec3::NEG_Z, Vec3::Y),
            (Vec3::NEG_X, Vec3::Z, Vec3::Y),
            (Vec3::Y, Vec3::X, Vec3::NEG_Z),
            (Vec3::NEG_Y, Vec3::X, Vec3::Z),
            (Vec3::Z, Vec3::X, Vec3::Y),
            (Vec3::NEG_Z, Vec3::NEG_X, Vec3::Y),
        ] {
            let corners = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                .map(|(a, b)| transform.transform_point((normal + u * a + v * b) * half));
            self.quad(corners, transform.rotation * normal, color);
        }
    }

    /// A square strut between two points.
    fn strut(&mut self, from: Vec3, to: Vec3, width: f32, color: Color) {
        let transform = Transform::from_translation((from + to) / 2.0)
            .with_rotation(Quat::from_rotation_arc(Vec3::X, (to - from).normalize()));
        self.cuboid(transform, Vec3::new(from.distance(to), width, width), color);
    }

    /// Sweep a line of the bowl's cross-section between two posts. Its points are depth and
    /// height; each comes with the color of the surface that leads to it.
    fn sweep<const N: usize>(
        &mut self,
        [a, b]: [Post; 2],
        mut from: [f32; 2],
        points: [([f32; 2], LinearRgba); N],
    ) {
        for (to, color) in points {
            let corners = [(a, from), (b, from), (b, to), (a, to)]
                .map(|(post, [depth, height])| post.at(depth, height));
            let normal = (corners[2] - corners[0]).cross(corners[3] - corners[1]);
            self.quad(corners, normal.normalize(), color);
            from = to;
        }
    }

    /// One block of the bowl: front wall, ranks with their crowd, back wall and roof. Half of
    /// the crowd goes to `extras`.
    fn ranks(
        &mut self,
        extras: &mut Self,
        posts: &[Post],
        half_length: f32,
        fans: &Fans,
        random: &mut Random,
    ) {
        let color = |r, g, b| Color::srgb(r, g, b).to_linear();
        let concrete = color(0.46, 0.46, 0.48);
        let steel = Color::srgb(0.32, 0.35, 0.40);
        for pair in posts.windows(2) {
            let pair = [pair[0], pair[1]];
            let [a, b] = pair;
            self.shell = false;
            let outward = (a.outward + b.outward).normalize();
            let facing = Post::facing(outward);
            let middle = |depth, height| (a.at(depth, height) + b.at(depth, height)) / 2.0;
            // Places at even distances of about `spacing`, and the distance.
            let row = |depth, height, spacing: f32| {
                let [a, b] = pair.map(|post| post.at(depth, height));
                let count = (a.distance(b) / spacing).round().max(1.0);
                let place = move |index| {
                    let position = a.lerp(b, (index as f32 + 0.5) / count);
                    Transform::from_translation(position).with_rotation(facing)
                };
                ((0..count as u32).map(place), a.distance(b) / count)
            };

            // The wall with the advertising ribbon stands on a kerb.
            let [low, high] = [RIBBON.x - 0.05, RIBBON.y + 0.05];
            let wall = [
                ([-0.06, low], concrete * 0.7),
                ([0.0, low], concrete),
                ([0.0, high], color(0.05, 0.055, 0.065)),
                ([0.0, WALL], color(0.10, 0.17, 0.33)),
            ];
            self.sweep(pair, [-0.06, 0.0], wall);
            let rail = color(0.70, 0.71, 0.73);
            let top = WALL + 0.05;
            self.sweep(
                pair,
                [-0.04, WALL],
                [([-0.04, top], rail), ([0.12, top], rail)],
            );

            for row in 0..ROWS {
                let y = FRONT + row as f32 * ROW.x;
                let front = 0.12 + row as f32 * ROW.y;
                let back = front + ROW.y;
                // The beams are aimed at the pitch. Only spill light reaches
                // the seats, falling off towards the back under the roof.
                let shade = 0.55 - 0.36 * row as f32 / ROWS as f32;
                let step = [
                    ([front, y], concrete * (0.35 * shade)),
                    ([back, y], concrete * (0.55 * shade)),
                ];
                self.sweep(pair, [front, y - ROW.x], step);
                let seats = color(0.12, 0.22, 0.46) * shade;
                let (rest, top) = (back - 0.12, y + 0.72);
                let seats = [([rest, top], seats), ([back - 0.04, top], seats)];
                self.sweep(pair, [rest, y + 0.38], seats);

                // Aisles separate the blocks.
                let (from, to) = (a.at(back - 0.34, y), b.at(back - 0.34, y));
                let length = from.distance(to);
                let [start, end] = pair.map(|post| if post.aisle { AISLE / 2.0 } else { 0.0 });
                let count = ((length - start - end) / SEAT).round();
                for seat in 0..count as u32 {
                    let along = start + (length - start - end) * (seat as f32 + 0.5) / count;
                    let seat = from.lerp(to, along / length);
                    let place = Transform::from_translation(seat).with_rotation(facing);
                    let builder = if random.next() < 0.5 {
                        &mut *self
                    } else {
                        &mut *extras
                    };
                    fans.seat(builder, place, seat.x / half_length, shade, random);
                }
            }

            // From outside, a low wall closes the space below the ranks.
            let depth = 0.12 + ROWS as f32 * ROW.y;
            let (outside, top) = (depth + 0.3, FRONT + ROWS as f32 * ROW.x);
            let facade = [
                ([outside, top - 0.35], color(0.20, 0.23, 0.30)),
                ([outside, top], rail),
            ];
            self.sweep([b, a], [outside, 0.0], facade);

            // Back wall with a glazed gallery, and a roof that rises towards the pitch. Its
            // ceiling reflects the lamps at the edge.
            self.shell = true;
            let (edge, lip) = (-0.4, ROOF + 0.7);
            let inside = [
                ([depth, ROOF], color(0.24, 0.26, 0.32)),
                ([edge, lip], LinearRgba::rgb(1.1, 1.15, 1.6)),
            ];
            self.sweep(pair, [depth, top - ROW.x], inside);
            let (windows, width) = row(depth, top + 1.4, 0.95);
            for window in windows {
                let light = LinearRgba::rgb(1.0, 0.60, 0.28) * (0.10 + 0.35 * random.next());
                self.cuboid(window, Vec3::new(width - 0.09, 0.8, 0.06), light);
            }
            let sheet = [([depth + 0.5, ROOF + 0.14], color(0.62, 0.64, 0.68))];
            self.sweep(pair, [edge, lip + 0.14], sheet);
            let fascia = [([edge, lip + 0.45], color(0.08, 0.17, 0.40))];
            self.sweep(pair, [edge, lip - 0.1], fascia);
            for lamp in row(edge + 0.12, lip - 0.12, 1.2).0 {
                let light = LinearRgba::rgb(7.0, 7.2, 7.4);
                self.cuboid(lamp, Vec3::new(0.7, 0.1, 0.16), light);
            }
            // Girders carry it in the middle of every section, out of the aisles.
            let hinge = middle(depth - 0.1, ROOF - 0.1);
            let tip = middle(edge + 0.1, lip - 0.1);
            self.strut(hinge, tip, 0.16, steel);
            let foot = middle(depth - 0.1, top + 0.4);
            self.strut(foot, hinge.lerp(tip, 0.55), 0.12, steel);
        }

        self.shell = false;
        // Sides build the steps at the seams to the corners.
        let corner = posts[0].outward != posts[posts.len() - 1].outward;
        let seams = usize::from(corner);
        let own = &posts[seams..posts.len() - seams];
        for post in own.iter().filter(|post| post.aisle) {
            for step in 0..ROWS * 2 {
                let depth = 0.24 + step as f32 * ROW.y / 2.0;
                let y = FRONT - 0.09 + step as f32 * ROW.x / 2.0;
                let place = Transform::from_translation(post.at(depth, y))
                    .with_rotation(Post::facing(post.outward));
                let size = Vec3::new(AISLE * 0.9, 0.2, 0.2);
                self.cuboid(place, size, Color::srgb(0.31, 0.31, 0.30));
            }
        }
    }

    /// A lamp panel on the roof, aimed at the center of the pitch.
    fn floodlight(&mut self, post: Post, head: Transform) {
        let steel = Color::srgb(0.36, 0.38, 0.40);
        let back = Vec3::new(post.outward.x, 0.0, post.outward.y) * 1.4;
        for x in [-0.9, 0.9] {
            let top = head.transform_point(Vec3::new(x, 0.0, 0.1));
            let foot = top.with_y(ROOF);
            self.strut(foot, top, 0.12, steel);
            self.strut(foot + back, top, 0.08, steel);
        }
        self.cuboid(head, Vec3::new(3.6, 1.7, 0.16), steel.to_linear() * 0.5);
        for x in -3..=3 {
            for y in -1..=1 {
                let lamp = Transform::from_xyz(x as f32 * 0.49, y as f32 * 0.52, -0.12);
                let light = LinearRgba::rgb(9.0, 8.8, 8.0);
                self.cuboid(head * lamp, Vec3::new(0.4, 0.42, 0.06), light);
            }
        }
    }

    /// Casing behind a video board and the rods that hang it from the roof.
    fn screen_frame(&mut self, board: Transform) {
        let size = SCREEN.extend(0.0) + 0.3;
        let casing = board * Transform::from_xyz(0.0, 0.0, -0.16);
        self.cuboid(casing, size, Color::srgb(0.055, 0.06, 0.07));
        for x in [-0.36, 0.36] {
            let rod = board.transform_point(Vec3::new(x * SCREEN.x, 0.5, -0.2));
            let top = rod.with_y(ROOF + 0.6);
            self.strut(rod, top, 0.1, Color::srgb(0.10, 0.11, 0.13));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        FieldConfiguration,
        bevy_mujoco::{MujocoWorldPlugin, SharedPhysics},
        parameters::default_ball_parameters,
        scene::{ball, robot},
    };

    /// Physics with the barrier and one object at rest.
    fn world(field: &FieldDimensions, object: MjcfObject) -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, MujocoWorldPlugin));
        app.world_mut().spawn(barrier(field));
        let object = app.world_mut().spawn((object, Transform::default())).id();
        app.update();
        (app, object)
    }

    #[test]
    fn bowl_is_closed_and_keeps_its_distance_from_every_pitch() {
        for (location, field) in FieldConfiguration::all() {
            let half = pitch_half_extent(&field.dimensions);
            let blocks = blocks(half);
            for (index, posts) in blocks.iter().enumerate() {
                let (end, next) = (posts[posts.len() - 1], blocks[(index + 1) % 8][0]);
                assert!(end.front.distance(next.front) < 1e-4);
                assert!(end.outward.distance(next.outward) < 1e-4);
                for post in posts {
                    let outside = (post.front.abs() - half).max(Vec2::ZERO).length();
                    assert!(outside > 1.5, "{} at {location}", post.front);
                }
            }
        }
    }

    #[test]
    fn barrier_stops_balls_all_around_every_pitch() {
        const RADIUS: f32 = 0.105;
        for (location, field) in FieldConfiguration::all() {
            let parameters = default_ball_parameters();
            let ball = ball::mjcf_object(RADIUS.into(), parameters);
            let (app, ball) = world(&field.dimensions, ball);
            let mut world = app.world().resource::<SharedPhysics>().lock();

            // Kick it at every section, and at every seam between two of them.
            let blocks = blocks(pitch_half_extent(&field.dimensions));
            let targets = blocks.iter().flat_map(|posts| {
                posts.windows(2).flat_map(|pair| {
                    let outward = (pair[0].outward + pair[1].outward).normalize();
                    let middle = (pair[0].front + pair[1].front) / 2.0;
                    [(pair[0].front, pair[0].outward), (middle, outward)]
                })
            });
            for (front, outward) in targets {
                let start = front - outward;
                let start = Transform::from_xyz(start.x, RADIUS, start.y);
                world.set_object_pose(ball, start).unwrap();
                let velocity = [outward.x, -outward.y, 0.0].map(|v| f64::from(v) * 10.0);
                world.data_mut().qvel_mut()[..3].copy_from_slice(&velocity);
                // A ball against the wall rests its center one radius in front of it.
                let mut reached = f32::MIN;
                for _ in 0..300 {
                    world.data_mut().step();
                    let position = world.object_pose(ball).unwrap().translation;
                    reached = reached.max((position.xz() - front).dot(outward));
                }
                assert!(
                    (-0.2..0.0).contains(&reached),
                    "a ball got to {reached} m from the wall at {front}, {location}"
                );
            }
        }
    }

    #[test]
    fn barrier_stops_robots() {
        let field = FieldDimensions::SPL_2025;
        let (app, robot) = world(&field, robot::mjcf_object(&crate::Paths::test()));
        let mut world = app.world().resource::<SharedPhysics>().lock();
        let wall = pitch_half_extent(&field).y + APRON;
        let start = Transform::from_xyz(0.0, 0.6, wall - 0.8);
        world.set_object_pose(robot, start).unwrap();
        // Thrown at the wall, whose side is at positive Z, MuJoCo's negative Y.
        world.data_mut().qvel_mut()[1] = -4.0;
        let mut reached = f32::MIN;
        for _ in 0..500 {
            world.data_mut().step();
            reached = reached.max(world.object_pose(robot).unwrap().translation.z);
        }
        assert!(
            (wall - 0.5..wall).contains(&reached),
            "the robot got to {reached}, the wall is at {wall}"
        );
    }
}
