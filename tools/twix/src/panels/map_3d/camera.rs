use super::{
    MapGizmos, Settings, ViewerData, convert_point, robot_to_display, transform_from_isometry,
};
use crate::panels::sample::SampleIdentity;
use bevy::{
    asset::RenderAssetUsages,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};
use image::{DynamicImage, RgbImage};
use linear_algebra::point;
use projection::intrinsic::Intrinsic;
use ros_z::{Message, message::WireDecoder};
use ros2::sensor_msgs::image::Image as RosImage;

const CAMERA_VIEWPORT_DEPTH: f32 = 1.0;
const FRUSTUM_COLOR: Color = Color::srgb(1.0, 0.85, 0.15);

#[derive(Component, Default)]
pub(super) struct CameraImagePlane {
    sample: Option<SampleIdentity>,
    size: Option<[u32; 2]>,
    valid: bool,
}

pub(super) fn setup(mut commands: Commands, mut materials: ResMut<Assets<StandardMaterial>>) {
    let material = materials.add(StandardMaterial {
        base_color: Color::srgba(1.0, 1.0, 1.0, 0.5),
        alpha_mode: AlphaMode::Blend,
        unlit: true,
        cull_mode: None,
        ..default()
    });
    commands.spawn((
        CameraImagePlane::default(),
        Mesh3d::default(),
        MeshMaterial3d(material),
        Visibility::Hidden,
    ));
}

pub(super) fn update_camera_image(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    image_plane: Single<(&mut CameraImagePlane, &MeshMaterial3d<StandardMaterial>)>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    if !settings.camera || data.localization.is_none() || data.camera_geometry.is_none() {
        return;
    }
    let Some(frame) = &data.camera_frame else {
        return;
    };
    let (mut plane, handle) = image_plane.into_inner();
    if plane.sample.as_ref().is_some_and(|old| old.matches(frame)) {
        return;
    }
    let Some(mut material) = materials.get_mut(&handle.0) else {
        *plane = default();
        log::error!("camera image material is missing");
        return;
    };

    let previous_size = plane.size.filter(|_| plane.valid);
    *plane = CameraImagePlane {
        sample: Some(frame.into()),
        ..default()
    };
    let frame = match <RosImage as Message>::Codec::deserialize(&frame.record.data) {
        Ok(image) => image,
        Err(error) => {
            log::warn!(
                "Failed to deserialize camera image on {} (record {}): {error}",
                frame.topic.name,
                frame.record.id
            );
            return;
        }
    };
    let size = [frame.width, frame.height];
    plane.size = Some(size);
    if size.contains(&0) {
        return;
    }
    let Ok(rgb) = RgbImage::try_from(frame) else {
        return;
    };
    let image = Image::from_dynamic(
        DynamicImage::ImageRgb8(rgb),
        true,
        RenderAssetUsages::RENDER_WORLD,
    );
    if previous_size == Some(size)
        && let Some(texture) = &material.base_color_texture
    {
        images
            .insert(texture.id(), image)
            .expect("camera texture exists");
    } else {
        // After a resize, rebind the material so it samples the new GPU texture.
        material.base_color_texture = Some(images.add(image));
    }
    plane.valid = true;
}

pub(super) fn update_camera_viewport(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    image_plane: Single<(
        &CameraImagePlane,
        &mut Mesh3d,
        &mut Transform,
        &mut Visibility,
    )>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut geometry: Local<Option<([u32; 2], Intrinsic)>>,
    mut gizmos: Gizmos<MapGizmos>,
) {
    let (plane, mut mesh, mut transform, mut visibility) = image_plane.into_inner();
    let (Some(camera), Some(size), Some(robot)) = (
        data.camera_geometry.filter(|_| settings.camera),
        plane.size.filter(|_| data.camera_frame.is_some()),
        robot_to_display(&data),
    ) else {
        *visibility = Visibility::Hidden;
        return;
    };
    *transform = transform_from_isometry(robot * camera.robot_to_camera.inner.inverse());
    *visibility = if plane.valid {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };

    let corners = camera_viewport_corners(size, camera.intrinsics);
    let key = (size, camera.intrinsics);
    if *geometry != Some(key) {
        mesh.0 = meshes.add(camera_image_plane_mesh(corners));
        *geometry = Some(key);
    }
    let [a, b, c, d] = corners.map(|corner| transform.transform_point(corner));
    for corner in [a, b, c, d] {
        gizmos.line(transform.translation, corner, FRUSTUM_COLOR);
    }
    gizmos.linestrip([a, b, c, d, a], FRUSTUM_COLOR);
}

fn camera_image_plane_mesh(corners: [Vec3; 4]) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        corners.map(|v| v.to_array()).to_vec(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
    );
    mesh.insert_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]));
    mesh
}

fn camera_viewport_corners(size: [u32; 2], mut intrinsics: Intrinsic) -> [Vec3; 4] {
    let [width, height] = size.map(|n| n.max(1) as f32);
    intrinsics.focals = intrinsics.focals.map(|focal| focal.max(f32::EPSILON));
    [[0.0, 0.0], [width, 0.0], [width, height], [0.0, height]].map(|[x, y]| {
        convert_point(
            (intrinsics.bearing(point![x, y]) * CAMERA_VIEWPORT_DEPTH)
                .inner
                .into(),
        )
    })
}
