use std::collections::HashMap;

use bevy::{
    asset::RenderAssetUsages,
    image::ImageSampler,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use color_eyre::eyre::ContextCompat;

use super::{
    mesh::{MeshParts, read_glb},
    object::ObjectPart,
};
use crate::bevy_mujoco::{MjcfObject, MujocoBody};

#[derive(Component)]
pub(crate) struct RobotHead;

#[derive(Component)]
pub(crate) struct RobotFoot;

/// The robot's own jersey material, recolored when the GameController assigns colors.
#[derive(Component)]
pub(crate) struct Jersey(pub Handle<StandardMaterial>);

const ROBOT_MJCF: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1_robot.xml");
/// Built from tools/models, see its README.
const MODEL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/k1.glb");
/// The model's material for the torso shell, which wears the jersey.
const SHELL: &str = "Pearl silver casing";

/// MuJoCo body and the node of the model that moves with it.
const LINKS: [(&str, &str); 23] = [
    ("Trunk", "K1"),
    ("Head_1", "aahead_yaw_link"),
    ("Head_2", "aahead_pitch_link"),
    ("Left_Arm_1", "aaleft_shoulder_pitch_link"),
    ("Left_Arm_2", "left_shoulder_roll_link"),
    ("Left_Arm_3", "left_elbow_pitch_link"),
    ("left_hand_link", "left_elbow_yaw_link"),
    ("Right_Arm_1", "aaright_shoulder_pitch_link"),
    ("Right_Arm_2", "right_shoulder_roll_link"),
    ("Right_Arm_3", "right_elbow_pitch_link"),
    ("right_hand_link", "right_elbow_yaw_link"),
    ("Left_Hip_Pitch", "left_hip_pitch_link"),
    ("Left_Hip_Roll", "left_hip_roll_link"),
    ("Left_Hip_Yaw", "left_hip_yaw_link"),
    ("Left_Shank", "left_knee_pitch_link"),
    ("Left_Ankle_Cross", "left_ankle_pitch_link"),
    ("left_foot_link", "left_ankle_roll_link"),
    ("Right_Hip_Pitch", "right_hip_pitch_link"),
    ("Right_Hip_Roll", "right_hip_roll_link"),
    ("Right_Hip_Yaw", "right_hip_yaw_link"),
    ("Right_Shank", "right_knee_pitch_link"),
    ("Right_Ankle_Cross", "right_ankle_pitch_link"),
    ("right_foot_link", "right_ankle_roll_link"),
];

/// Shank, foot, crank and the number that the model appends to the crank's rod and clevis.
const LINKAGES: [[&str; 4]; 4] = [
    ["Left_Shank", "left_foot_link", "Crank_Up", ""],
    ["Left_Shank", "left_foot_link", "Crank_Down", ".001"],
    ["Right_Shank", "right_foot_link", "Crank_Up.001", ".002"],
    ["Right_Shank", "right_foot_link", "Crank_Down.001", ".003"],
];

/// A motor crank in the shank and the rod with which it tilts the foot. MuJoCo drives the
/// ankle directly, so the crank follows the foot here.
#[derive(Clone, Copy)]
struct Linkage {
    /// The crank's axis in the shank. It turns around Z.
    pivot: Vec3,
    /// The rod's upper end on the crank, and its orientation there at rest.
    bearing: Transform,
    /// The rod's lower end on the foot, and from the pivot at rest.
    clevis: Vec3,
    rest: Vec3,
}

impl Linkage {
    /// Place crank and rod so that the rod reaches from the crank to `end`, seen from the pivot.
    fn solve(&self, end: Vec3) -> (Transform, Transform) {
        let bearing = self.bearing.translation;
        let length = bearing.distance_squared(self.rest);
        // Two crank angles fit the rod's length. Stay on the side of the assembled robot.
        let side = bearing.xy().perp_dot(self.rest.xy()).signum();
        let [radius, distance] = [bearing, end].map(|v| v.xy().length());
        let across = (end.z - bearing.z).powi(2);
        let cosine =
            (radius * radius + distance * distance + across - length) / (2.0 * radius * distance);
        let angle =
            end.xy().to_angle() - side * cosine.clamp(-1.0, 1.0).acos() - bearing.xy().to_angle();
        let crank = Quat::from_rotation_z(angle);
        let swing = Quat::from_rotation_arc(
            (self.rest - bearing).normalize(),
            (crank.inverse() * end - bearing).normalize(),
        );
        (
            Transform::from_translation(self.pivot).with_rotation(crank),
            Transform::from_translation(bearing).with_rotation(swing * self.bearing.rotation),
        )
    }
}

/// Sits on a crank, whose parent is the shank.
#[derive(Component)]
pub(super) struct AnkleDrive {
    linkage: Linkage,
    foot: Entity,
    rod: Entity,
}

pub(super) fn drive_ankles(
    drives: Query<(Entity, &AnkleDrive, &ChildOf)>,
    mut transforms: Query<&mut Transform>,
) {
    for (crank, drive, shank) in &drives {
        let Ok([shank, foot]) = transforms.get_many([shank.parent(), drive.foot]) else {
            continue;
        };
        let clevis = foot.transform_point(drive.linkage.clevis);
        let end = shank.rotation.inverse() * (clevis - shank.translation) - drive.linkage.pivot;
        let placed = drive.linkage.solve(end);
        if let Ok([mut crank, mut rod]) = transforms.get_many_mut([crank, drive.rod]) {
            (*crank, *rod) = placed;
        }
    }
}

/// The parsed model: one mesh per moving part, with its colors in a shared palette.
pub(super) struct Model {
    parts: HashMap<String, Mesh>,
    shell: Mesh,
    linkages: [Linkage; 4],
    palette: [Image; 2],
}

pub(super) fn load_model() -> color_eyre::Result<Model> {
    let (document, blob) = read_glb(MODEL)?;
    let count = document.materials().count();

    // Reflections depend on roughness and metal, so each material keeps its own. One texel per
    // material lets a whole link share a single draw call.
    let (mut colors, mut surfaces) = (Vec::new(), Vec::new());
    for material in document.materials() {
        let surface = material.pbr_metallic_roughness();
        let [r, g, b, a] = surface.base_color_factor();
        colors.extend(Color::linear_rgba(r, g, b, a).to_srgba().to_u8_array());
        let byte = |value: f32| (value * 255.0).round() as u8;
        surfaces.extend([
            0,
            byte(surface.roughness_factor()),
            byte(surface.metallic_factor()),
            255,
        ]);
    }
    let texture = |texels, format| {
        let size = Extent3d {
            width: count as u32,
            ..default()
        };
        let usages = RenderAssetUsages::default();
        let mut image = Image::new(size, TextureDimension::D2, texels, format, usages);
        image.sampler = ImageSampler::nearest();
        image
    };
    let palette = [
        texture(colors, TextureFormat::Rgba8UnormSrgb),
        texture(surfaces, TextureFormat::Rgba8Unorm),
    ];

    let mut parts = HashMap::new();
    let mut shell = MeshParts::default();
    let mut poses = HashMap::new();
    let mut open: Vec<_> = document
        .scenes()
        .flat_map(|scene| scene.nodes())
        .map(|node| (node, Mat4::IDENTITY))
        .collect();
    while let Some((node, parent)) = open.pop() {
        let pose = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
        let name = node.name().unwrap_or_default().to_owned();
        let mut part = MeshParts::default();
        for primitive in node.mesh().iter().flat_map(|mesh| mesh.primitives()) {
            let material = primitive.material();
            let texel = (material.index().unwrap_or(0) as f32 + 0.5) / count as f32;
            let target = if material.name() == Some(SHELL) {
                &mut shell
            } else {
                &mut part
            };
            target.read(&primitive, &blob)?;
            target
                .uvs
                .resize(target.positions.len(), Vec2::new(texel, 0.5));
        }
        open.extend(node.children().map(|child| (child, pose)));
        poses.insert(name.clone(), pose);
        // Camera frames and linkage anchors have a pose but no geometry.
        if !part.positions.is_empty() {
            parts.insert(name, part.finish());
        }
    }

    let missing = |name: &str| format!("the model has no {name}");
    for (_, node) in LINKS {
        parts.get(node).wrap_err_with(|| missing(node))?;
    }
    let pose = |name: &str| poses.get(name).copied().wrap_err_with(|| missing(name));
    let node = |body: &str| LINKS.iter().find(|link| link.0 == body).unwrap().1;
    let mut linkages = Vec::new();
    for [shank, foot, crank, number] in LINKAGES {
        let [shank, foot, crank] = [pose(node(shank))?, pose(node(foot))?, pose(crank)?];
        let clevis = pose(&format!("Clevis{number}"))?.w_axis.truncate();
        let rod = pose(&format!("Rod bearing{number}"))?;
        linkages.push(Linkage {
            pivot: (shank.inverse() * crank).w_axis.truncate(),
            bearing: Transform::from_matrix(crank.inverse() * rod),
            clevis: foot.inverse().transform_point3(clevis),
            rest: crank.inverse().transform_point3(clevis),
        });
    }
    Ok(Model {
        parts,
        shell: shell.finish(),
        linkages: linkages.try_into().ok().expect("one per entry"),
        palette,
    })
}

pub struct RobotAssets {
    parts: HashMap<String, Handle<Mesh>>,
    shell: Handle<Mesh>,
    linkages: [Linkage; 4],
    material: Handle<StandardMaterial>,
}

impl RobotAssets {
    pub(super) fn load(world: &mut World, model: Model) -> Self {
        let mut images = world.resource_mut::<Assets<Image>>();
        let [color, surface] = model.palette.map(|image| images.add(image));
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial {
                base_color_texture: Some(color),
                metallic_roughness_texture: Some(surface),
                metallic: 1.0,
                perceptual_roughness: 1.0,
                ..default()
            });
        let mut meshes = world.resource_mut::<Assets<Mesh>>();
        let mut add = |mut mesh: Mesh| {
            // Clicks pick robots by their meshes.
            mesh.asset_usage = RenderAssetUsages::default();
            meshes.add(mesh)
        };
        let parts = model.parts.into_iter();
        Self {
            shell: add(model.shell),
            parts: parts.map(|(name, mesh)| (name, add(mesh))).collect(),
            linkages: model.linkages,
            material,
        }
    }

    fn part(&self, node: &str) -> impl Bundle + use<> {
        (
            Mesh3d(self.parts[node].clone()),
            MeshMaterial3d(self.material.clone()),
        )
    }
}

pub(crate) fn mjcf_object() -> MjcfObject {
    MjcfObject::from_shared_file(ROBOT_MJCF, "Trunk")
        .with_free_joint("world_joint")
        .grounded()
}

pub fn spawn(
    commands: &mut Commands,
    assets: &RobotAssets,
    jersey: Handle<StandardMaterial>,
    transform: Transform,
) -> Entity {
    let owner = commands
        .spawn((mjcf_object(), transform, Jersey(jersey.clone())))
        .id();
    let bound = |body: &str| {
        (
            Name::new(body.to_owned()),
            ObjectPart(owner),
            MujocoBody::new(owner, body),
            Transform::default(),
            Visibility::Hidden,
        )
    };
    let links = LINKS.map(|(body, node)| {
        let mut part = commands.spawn((bound(body), assets.part(node)));
        if body == "Head_2" {
            part.insert(RobotHead);
        }
        if body.ends_with("_foot_link") {
            part.insert(RobotFoot);
        }
        part.id()
    });
    commands.spawn((
        bound("Trunk"),
        Mesh3d(assets.shell.clone()),
        MeshMaterial3d(jersey),
    ));

    let link = |body| links[LINKS.iter().position(|link| link.0 == body).unwrap()];
    for ([shank, foot, crank, number], linkage) in LINKAGES.into_iter().zip(assets.linkages) {
        let rod = assets.part(&format!("Rod bearing{number}"));
        let rod = commands.spawn((rod, Transform::default())).id();
        commands
            .spawn((
                assets.part(crank),
                Transform::default(),
                AnkleDrive {
                    linkage,
                    foot: link(foot),
                    rod,
                },
                ChildOf(link(shank)),
            ))
            .add_child(rod);
    }

    owner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ankle_rods_keep_their_length_and_stay_on_crank_and_foot() {
        for linkage in load_model().unwrap().linkages {
            let (crank, rod) = linkage.solve(linkage.rest);
            assert!(crank.rotation.angle_between(Quat::IDENTITY) < 1e-2);
            assert!(rod.rotation.angle_between(linkage.bearing.rotation) < 1e-2);

            let length = linkage.bearing.translation.distance(linkage.rest);
            let ankle = linkage.rest - linkage.clevis;
            // The joint limits, where pitch turns around the negative Z axis.
            for (pitch, roll) in [
                (-0.87, 0.0),
                (0.345, 0.0),
                (0.0, 0.345),
                (0.0, -0.345),
                (-0.4, 0.2),
            ] {
                let tilt = Quat::from_rotation_z(-pitch) * Quat::from_rotation_x(roll);
                let end = ankle + tilt * linkage.clevis;
                let (crank, rod) = linkage.solve(end);
                let bearing = crank.rotation * linkage.bearing.translation;
                let reached = bearing.distance(end);
                assert!((reached - length).abs() < 1e-4, "{pitch} {roll}: {reached}");
                let along = linkage.bearing.rotation.inverse()
                    * (linkage.rest - linkage.bearing.translation);
                let tip = crank.rotation * (rod.translation + rod.rotation * along);
                assert!(tip.distance(end) < 1e-4);
            }
        }
    }
}
