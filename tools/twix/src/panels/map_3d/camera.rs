use super::{
    Settings, ViewerData, convert_point, empty_mesh, robot_to_display, transform_from_isometry,
};
use bevy::{
    asset::RenderAssetUsages,
    mesh::{Indices, PrimitiveTopology},
    prelude::*,
};

use image::{DynamicImage, RgbImage};
use linear_algebra::point;
use projection::intrinsic::Intrinsic;
use ros_z::pubsub::PublicationId;

const CAMERA_VIEWPORT_DEPTH: f32 = 1.0;

type CameraViewportComponents = (
    &'static Mesh3d,
    &'static mut Transform,
    &'static mut Visibility,
);
type CameraImagePlaneFilter = (With<CameraImagePlane>, Without<CameraFrustum>);

#[derive(Component)]
pub(super) struct CameraFrustum;

#[derive(Component)]
pub(super) struct CameraImagePlane {
    texture: Handle<Image>,
    size: Option<UVec2>,
    publication: Option<PublicationId>,
    valid: bool,
}

pub(super) fn setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
) {
    let frustum_material = materials.add(StandardMaterial {
        base_color: Color::srgb(1.0, 0.85, 0.15),
        unlit: true,
        ..default()
    });
    let camera_image_texture = images.add(Image::transparent());
    let camera_image_material = materials.add(StandardMaterial {
        base_color: Color::srgba(1.0, 1.0, 1.0, 0.5),
        base_color_texture: Some(camera_image_texture.clone()),
        alpha_mode: AlphaMode::Blend,
        unlit: true,
        cull_mode: None,
        ..default()
    });
    commands.spawn((
        CameraFrustum,
        Mesh3d(meshes.add(empty_mesh(PrimitiveTopology::LineList))),
        MeshMaterial3d(frustum_material),
        Transform::default(),
        Visibility::Hidden,
    ));
    commands.spawn((
        CameraImagePlane {
            texture: camera_image_texture,
            size: None,
            publication: None,
            valid: false,
        },
        Mesh3d(meshes.add(empty_mesh(PrimitiveTopology::TriangleList))),
        MeshMaterial3d(camera_image_material),
        Transform::default(),
        Visibility::Hidden,
    ));
}

pub(super) fn update_camera_viewport(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    frustum: Single<CameraViewportComponents, With<CameraFrustum>>,
    image_plane: Single<CameraViewportComponents, CameraImagePlaneFilter>,
    mut meshes: ResMut<Assets<Mesh>>,
    texture: Single<&CameraImagePlane>,
    mut geometry: Local<Option<([u32; 2], Intrinsic)>>,
) {
    let (frustum_mesh, mut frustum_transform, mut frustum_visibility) = frustum.into_inner();
    let (plane_mesh, mut plane_transform, mut plane_visibility) = image_plane.into_inner();
    let (Some(camera), Some(frame), Some(robot)) = (
        data.camera_geometry.filter(|_| settings.camera),
        data.camera_frame.as_ref(),
        robot_to_display(&data),
    ) else {
        *frustum_visibility = Visibility::Hidden;
        *plane_visibility = Visibility::Hidden;
        return;
    };
    let transform = transform_from_isometry(robot * camera.robot_to_camera.inner.inverse());
    *frustum_transform = transform;
    *plane_transform = transform;
    *frustum_visibility = Visibility::Visible;
    *plane_visibility = if texture.valid {
        Visibility::Visible
    } else {
        Visibility::Hidden
    };

    let size = [frame.value.width, frame.value.height];
    let key = (size, camera.intrinsics);
    if *geometry == Some(key) {
        return;
    }
    *geometry = Some(key);
    let corners = camera_viewport_corners(size, camera.intrinsics, CAMERA_VIEWPORT_DEPTH);
    meshes
        .insert(frustum_mesh.id(), camera_frustum_mesh(corners))
        .expect("camera frustum mesh handle should be valid");
    meshes
        .insert(plane_mesh.id(), camera_image_plane_mesh(corners))
        .expect("camera image plane mesh handle should be valid");
}

pub(super) fn update_camera_image(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    mut image_plane: Single<(&mut CameraImagePlane, &MeshMaterial3d<StandardMaterial>)>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    if !settings.camera || data.localization.is_none() || data.camera_geometry.is_none() {
        return;
    }
    let Some(frame) = &data.camera_frame else {
        return;
    };
    let (image_plane, material_handle) = &mut *image_plane;
    if image_plane.publication == Some(frame.publication_id) {
        return;
    }
    image_plane.publication = Some(frame.publication_id);
    image_plane.valid = false;
    if frame.value.width == 0 || frame.value.height == 0 {
        return;
    }
    let Ok(rgb) = RgbImage::try_from(frame.value.clone()) else {
        return;
    };
    let size = UVec2::new(rgb.width(), rgb.height());
    let image = Image::from_dynamic(
        DynamicImage::ImageRgb8(rgb),
        true,
        RenderAssetUsages::RENDER_WORLD,
    );
    if image_plane.size != Some(size) {
        let Some(mut material) = materials.get_mut(&material_handle.0) else {
            image_plane.publication = None;
            log::error!("camera image material is missing");
            return;
        };
        // After a resize, rebind the material so it samples the new GPU texture.
        image_plane.texture = images.add(image);
        image_plane.size = Some(size);
        material.base_color_texture = Some(image_plane.texture.clone());
    } else {
        images
            .insert(image_plane.texture.id(), image)
            .expect("camera texture exists");
    }
    image_plane.valid = true;
}

fn camera_frustum_mesh(corners: [[f32; 3]; 4]) -> Mesh {
    let mut positions = Vec::with_capacity(16);

    for corner in corners {
        positions.push(camera_point(corner));
        positions.push(camera_point([0.0, 0.0, 0.0]));
    }
    for [start, end] in [[0, 1], [1, 2], [2, 3], [3, 0]] {
        positions.push(camera_point(corners[start]));
        positions.push(camera_point(corners[end]));
    }

    let mut mesh = Mesh::new(PrimitiveTopology::LineList, RenderAssetUsages::RENDER_WORLD);
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh
}

fn camera_image_plane_mesh(corners: [[f32; 3]; 4]) -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, corners.map(camera_point).to_vec());
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 1.0, 0.0]; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
    );
    mesh.insert_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]));
    mesh
}

fn camera_viewport_corners(size: [u32; 2], mut intrinsics: Intrinsic, depth: f32) -> [[f32; 3]; 4] {
    let [width, height] = size.map(|n| n.max(1) as f32);
    intrinsics.focals = intrinsics.focals.map(|focal| focal.max(f32::EPSILON));
    [[0.0, 0.0], [width, 0.0], [width, height], [0.0, height]]
        .map(|[x, y]| (intrinsics.bearing(point![x, y]) * depth).inner.into())
}

fn camera_point(point: [f32; 3]) -> [f32; 3] {
    convert_point(point).to_array()
}
