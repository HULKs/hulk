use super::{MapGizmos, Settings, ViewerData, convert_point};
use bevy::prelude::*;

const COLOR: Color = Color::srgb(1.0, 0.1, 0.72);

pub(super) fn update(
    data: Res<ViewerData>,
    settings: Res<Settings>,
    mut gizmos: Gizmos<MapGizmos>,
) {
    if !settings.associations {
        return;
    }
    let (Some(frame), Some(camera), Some(robot_to_field)) = (
        &data.field_mark_associations,
        &data.camera_geometry,
        data.localization,
    ) else {
        return;
    };
    let camera_to_field = robot_to_field * camera.robot_to_camera.inverse();
    let origin = camera_to_field.translation();
    for association in &frame.value.inner.associations {
        let ray = camera_to_field * camera.intrinsics.bearing(association.detection);
        let depth = -origin.z() / ray.z();
        if !depth.is_finite() || depth <= 0.0 {
            continue;
        }
        let projected = origin + ray * depth;
        let lift = Vec3::Y * 0.08;
        let start = convert_point(projected.inner.coords.into()) + lift;
        let end = convert_point(association.field_point.inner.coords.into()) + lift;
        if !start.is_finite() || !end.is_finite() {
            continue;
        }
        gizmos.line(start, end, COLOR);
        for (center, size) in [(start, 0.07), (end, 0.1)] {
            for offset in [Vec3::X * size, Vec3::Z * size] {
                gizmos.line(center - offset, center + offset, COLOR);
            }
        }
    }
}
