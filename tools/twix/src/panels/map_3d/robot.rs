use super::{
    RobotKinematics, Settings, ViewerData, convert_point, robot_to_display, transform_from_isometry,
};
use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology, prelude::*};

#[derive(Component)]
pub(super) struct RobotLink {
    descriptor: &'static LinkDescriptor,
}

#[derive(Clone, Copy)]
enum RobotMaterial {
    SilverPlastic,
    BlackPlastic,
    BlackMetalRough,
    Logo,
}

impl RobotMaterial {
    fn material(self, materials: &mut Assets<StandardMaterial>) -> Handle<StandardMaterial> {
        let (color, metallic, roughness, reflectance) = match self {
            Self::SilverPlastic => (Color::srgba(0.8, 0.8, 0.8, 1.0), 0.0, 0.5, 0.0),
            Self::BlackPlastic => (Color::srgba(0.1, 0.1, 0.1, 1.0), 0.0, 0.5, 0.0),
            Self::BlackMetalRough => (Color::srgba(0.1, 0.1, 0.1, 1.0), 0.1, 0.9, 0.1),
            Self::Logo => (
                Color::srgba(0.792_156_9, 0.819_607_85, 0.933_333_34, 1.0),
                0.0,
                0.5,
                0.0,
            ),
        };

        materials.add(StandardMaterial {
            base_color: color,
            metallic,
            perceptual_roughness: roughness,
            reflectance,
            ..default()
        })
    }
}

struct LinkDescriptor {
    name: &'static str,
    mesh: &'static [u8],
    material: RobotMaterial,
    link_to_robot: fn(&RobotKinematics) -> nalgebra::Isometry3<f32>,
    fallback_translation: [f32; 3],
}

macro_rules! link {
    ($name:literal, $material:ident, $($transform:ident).+, $fallback:expr) => {
        LinkDescriptor {
            name: $name,
            mesh: include_bytes!(concat!(
                "../../../../mujoco-simulator/mujoco-simulator/K1/meshes/",
                $name,
                ".STL"
            )),
            material: RobotMaterial::$material,
            link_to_robot: |kinematics| kinematics.$($transform).+.inner,
            fallback_translation: $fallback,
        }
    };
}

const LINK_DESCRIPTORS: &[LinkDescriptor] = &[
    link!(
        "Trunk",
        SilverPlastic,
        torso.torso_to_robot,
        [0.0, 0.0, 0.6]
    ),
    link!("K1logo", Logo, torso.torso_to_robot, [0.0, 0.0, 0.6]),
    link!(
        "Head_1",
        BlackPlastic,
        head.neck_to_robot,
        [0.0056, 0.0, 0.8149]
    ),
    link!(
        "Head_2",
        BlackPlastic,
        head.head_to_robot,
        [0.0056, 0.0, 0.8479]
    ),
    link!(
        "Left_Arm_1",
        BlackMetalRough,
        left_arm.inner_shoulder_to_robot,
        [0.0, 0.077, 0.7845]
    ),
    link!(
        "Left_Arm_2",
        BlackMetalRough,
        left_arm.outer_shoulder_to_robot,
        [0.0025, 0.145, 0.771]
    ),
    link!(
        "Left_Arm_3",
        BlackMetalRough,
        left_arm.upper_arm_to_robot,
        [0.0025, 0.189_428, 0.771]
    ),
    link!(
        "Left_Arm_4",
        BlackMetalRough,
        left_arm.forearm_to_robot,
        [0.0025, 0.310_928, 0.771]
    ),
    link!(
        "Right_Arm_1",
        BlackMetalRough,
        right_arm.inner_shoulder_to_robot,
        [0.0, -0.077, 0.7845]
    ),
    link!(
        "Right_Arm_2",
        BlackMetalRough,
        right_arm.outer_shoulder_to_robot,
        [0.0025, -0.145, 0.771]
    ),
    link!(
        "Right_Arm_3",
        BlackMetalRough,
        right_arm.upper_arm_to_robot,
        [0.0025, -0.189_428, 0.771]
    ),
    link!(
        "Right_Arm_4",
        BlackMetalRough,
        right_arm.forearm_to_robot,
        [0.0025, -0.310_928, 0.771]
    ),
    link!(
        "Left_Hip_Pitch",
        BlackMetalRough,
        left_leg.pelvis_to_robot,
        [0.0, 0.096, 0.523]
    ),
    link!(
        "Left_Hip_Roll",
        BlackMetalRough,
        left_leg.hip_to_robot,
        [0.0, 0.096, 0.497]
    ),
    link!(
        "Left_Hip_Yaw",
        BlackMetalRough,
        left_leg.thigh_to_robot,
        [0.012, 0.096, 0.4485]
    ),
    link!(
        "Left_Shank",
        BlackPlastic,
        left_leg.tibia_to_robot,
        [-0.002, 0.096, 0.3315]
    ),
    link!(
        "Left_Ankle_Cross",
        BlackPlastic,
        left_leg.ankle_to_robot,
        [-0.001_802_94, 0.0962, 0.08631]
    ),
    link!(
        "Left_Foot",
        SilverPlastic,
        left_leg.foot_to_robot,
        [-0.001_802_94, 0.0962, 0.08631]
    ),
    link!(
        "Right_Hip_Pitch",
        BlackMetalRough,
        right_leg.pelvis_to_robot,
        [0.0, -0.096, 0.523]
    ),
    link!(
        "Right_Hip_Roll",
        BlackMetalRough,
        right_leg.hip_to_robot,
        [0.0, -0.096, 0.497]
    ),
    link!(
        "Right_Hip_Yaw",
        BlackMetalRough,
        right_leg.thigh_to_robot,
        [0.012, -0.096, 0.4485]
    ),
    link!(
        "Right_Shank",
        BlackPlastic,
        right_leg.tibia_to_robot,
        [-0.002, -0.096, 0.3315]
    ),
    link!(
        "Right_Ankle_Cross",
        BlackPlastic,
        right_leg.ankle_to_robot,
        [-0.001_802_94, -0.0962, 0.08631]
    ),
    link!(
        "Right_Foot",
        SilverPlastic,
        right_leg.foot_to_robot,
        [-0.001_802_94, -0.0962, 0.08631]
    ),
];

pub(super) fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    use RobotMaterial::*;
    // Keep enum order: each RobotMaterial discriminant indexes this array.
    let handles = [SilverPlastic, BlackPlastic, BlackMetalRough, Logo]
        .map(|material| material.material(&mut materials));

    for descriptor in LINK_DESCRIPTORS {
        let mesh = match load_binary_stl(descriptor.mesh) {
            Ok(mesh) => mesh,
            Err(error) => {
                log::warn!("failed to load {}: {error}", descriptor.name);
                continue;
            }
        };

        commands.spawn((
            Name::new(descriptor.name),
            RobotLink { descriptor },
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(handles[descriptor.material as usize].clone()),
            Transform::default(),
        ));
    }
}

pub(super) fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    mut links: Query<(&RobotLink, &mut Transform, &mut Visibility)>,
) {
    let robot_to_display = robot_to_display(&data);

    for (link, mut transform, mut visibility) in &mut links {
        let Some(robot_to_display) = robot_to_display.filter(|_| settings.robot) else {
            *visibility = Visibility::Hidden;
            continue;
        };
        *visibility = Visibility::Visible;
        let link_to_robot = data
            .robot_kinematics
            .as_ref()
            .map(|kinematics| (link.descriptor.link_to_robot)(&kinematics.value.inner))
            .unwrap_or_else(|| {
                let [x, y, z] = link.descriptor.fallback_translation;
                nalgebra::Isometry3::translation(x, y, z)
            });
        *transform = transform_from_isometry(robot_to_display * link_to_robot);
    }
}

fn load_binary_stl(bytes: &[u8]) -> Result<Mesh, String> {
    let (count, records) = bytes
        .get(80..)
        .and_then(|bytes| bytes.split_first_chunk::<4>())
        .ok_or("file is too short to be a binary STL")?;
    let triangle_count = u32::from_le_bytes(*count) as usize;
    let (triangles, _) = records.as_chunks::<50>();
    if triangles.len() < triangle_count {
        return Err(format!(
            "expected {triangle_count} triangles, got {}",
            triangles.len()
        ));
    }

    let mut positions = Vec::with_capacity(triangle_count * 3);
    let mut normals = Vec::with_capacity(triangle_count * 3);

    for record in triangles.iter().take(triangle_count) {
        let (floats, _) = record.as_chunks::<4>();
        let vector =
            |i: usize| convert_point([i, i + 1, i + 2].map(|j| f32::from_le_bytes(floats[j])));
        let triangle = [3, 6, 9].map(vector);
        let [a, b, c] = triangle;
        let normal = vector(0)
            .try_normalize()
            .unwrap_or_else(|| (b - a).cross(c - a).normalize_or_zero());

        positions.extend(triangle.map(|vertex| vertex.to_array()));
        normals.extend([normal.to_array(); 3]);
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0, 0.0]; triangle_count * 3]);
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_meshes_parse_and_truncated_stl_is_rejected() {
        assert_eq!(LINK_DESCRIPTORS.len(), 24);
        assert!(load_binary_stl(&[]).is_err());
        for descriptor in LINK_DESCRIPTORS {
            let mesh = load_binary_stl(descriptor.mesh)
                .unwrap_or_else(|error| panic!("{}: {error}", descriptor.name));
            let triangle_count =
                u32::from_le_bytes(descriptor.mesh[80..84].try_into().unwrap()) as usize;
            assert!(triangle_count > 0, "{}", descriptor.name);
            assert_eq!(
                mesh.count_vertices(),
                triangle_count * 3,
                "{}",
                descriptor.name
            );
            assert!(load_binary_stl(&descriptor.mesh[..84]).is_err());
        }

        // Zero normal, vertices at the origin, +X and +Y: +Z maps to Bevy's +Y.
        let mut stl = [0; 84 + 50];
        stl[80..84].copy_from_slice(&1u32.to_le_bytes());
        stl[108..112].copy_from_slice(&1f32.to_le_bytes());
        stl[124..128].copy_from_slice(&1f32.to_le_bytes());
        let mesh = load_binary_stl(&stl).unwrap();
        let normals = mesh
            .attribute(Mesh::ATTRIBUTE_NORMAL)
            .unwrap()
            .as_float3()
            .unwrap();
        assert_eq!(normals, &[Vec3::Y.to_array(); 3]);
    }
}
