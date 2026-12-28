use eframe::{egui_wgpu::RenderState, wgpu::PollType};

async fn headless_render_state() -> RenderState {
    let config = crate::wgpu_configuration();
    let instance = config.wgpu_setup.new_instance().await;
    let render_state = RenderState::create(&config, &instance, None, Default::default())
        .await
        .expect("headless WGPU adapter/device creation failed");
    assert!(
        crate::supports_bevy(&render_state.device),
        "GPU smoke test requires at least {} storage buffers per shader stage",
        crate::BEVY_STORAGE_BUFFERS
    );
    render_state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
#[ignore = "requires a working WGPU adapter"]
async fn gpu_camera_image_is_transparent_and_updates_after_resize() {
    use super::{RobotCamera, Settings, ViewerData, camera};
    use crate::panels::tests::sample;
    use bevy::{
        camera::RenderTarget,
        core_pipeline::tonemapping::Tonemapping,
        prelude::*,
        render::{
            gpu_readback::{Readback, ReadbackComplete},
            render_resource::{TextureFormat, TextureUsages},
        },
        transform::TransformSystems,
    };
    use egui_bevy::BevyWidget;
    use linear_algebra::{Isometry3, point};
    use projection::Pinhole;
    use ros2::sensor_msgs::image::Image as RosImage;

    #[derive(Default, Resource)]
    struct Pixels(Vec<u8>);

    let render_state = headless_render_state().await;
    let mut widget = BevyWidget::new(render_state.clone());
    let app = &mut widget.bevy_app;
    let mut target = Image::new_target_texture(512, 512, TextureFormat::Rgba8UnormSrgb, None);
    target.texture_descriptor.usage |= TextureUsages::COPY_SRC;
    let target = app.world_mut().resource_mut::<Assets<Image>>().add(target);
    let camera_target = target.clone();
    app.add_plugins((super::setup_map_gizmos, super::field::plugin))
        .insert_resource(Settings::default())
        .insert_resource(ViewerData {
            camera_geometry: Some(RobotCamera {
                extrinsic: Isometry3::identity(),
                intrinsic: Pinhole::new(nalgebra::vector![8.0, 8.0], point![4.0, 4.0]),
            }),
            ..default()
        })
        .init_resource::<Pixels>()
        .add_systems(Startup, camera::setup)
        .add_systems(
            Update,
            (camera::update_camera_image, camera::update_camera_viewport).chain(),
        )
        .add_systems(
            PostUpdate,
            (move |mut cameras: Query<
                (
                    &mut Transform,
                    &mut RenderTarget,
                    &mut Camera,
                    &mut Tonemapping,
                ),
                With<Camera3d>,
            >| {
                for (mut transform, mut render_target, mut camera, mut tonemapping) in &mut cameras
                {
                    *transform = Transform::from_xyz(0.0, 3.0, 0.0).looking_at(Vec3::Y, Vec3::Z);
                    *render_target = RenderTarget::Image(camera_target.clone().into());
                    camera.clear_color = Color::srgb(0.0, 0.0, 1.0).into();
                    *tonemapping = Tonemapping::None;
                }
            })
            .before(TransformSystems::Propagate),
        );
    app.finish();
    app.cleanup();

    // Check the rendered pixels. Allocating a texture alone doesn't prove the scene rendered.
    app.world_mut().spawn(Readback::texture(target)).observe(
        |event: On<ReadbackComplete>, mut pixels: ResMut<Pixels>| pixels.0 = event.data.clone(),
    );
    let render = |app: &mut App| {
        for _ in 0..8 {
            app.update();
            render_state
                .device
                .poll(PollType::wait_indefinitely())
                .unwrap();
        }
        let pixels = &app.world().resource::<Pixels>().0;
        assert_eq!(pixels.len(), 512 * 512 * 4);
        // Sample inside the plane, away from the converging frustum rays.
        let offset = (256 * 512 + 278) * 4;
        <[u8; 4]>::try_from(&pixels[offset..offset + 4]).unwrap()
    };
    // The white halfway line should fully cover the grass, away from the origin axes.
    render(app);
    let (pixels, _) = app.world().resource::<Pixels>().0.as_chunks::<4>();
    assert_eq!(pixels[64 * 512 + 256], [255; 4]);
    let grass = pixels[64 * 512 + 288];
    assert!(grass[1] > grass[0]);
    // At this height the center circle crosses the middle row outside the axes.
    assert!(pixels[256 * 512..256 * 512 + 160].contains(&[255; 4]));
    app.world_mut().resource_mut::<Settings>().field = false;
    let background = render(app);
    assert!(background[2] > 200 && background[0] < 20, "{background:?}");

    for (id, width, color) in [
        (1, 8, Some([255, 0, 0])),
        (2, 8, Some([0, 255, 0])),
        (3, 16, Some([255, 255, 0])),
        (4, 16, None), // Missing RGB data despite nonzero dimensions.
        (5, 16, Some([255, 0, 0])),
    ] {
        let image = RosImage {
            width,
            height: 8,
            step: width * 3,
            encoding: "rgb8".into(),
            data: color
                .map(|rgb| rgb.repeat((width * 8) as usize))
                .unwrap_or_default(),
            ..default()
        };
        app.world_mut().resource_mut::<ViewerData>().camera_frame =
            Some(sample("/image", id, id as i64, &image));
        if id == 1 {
            let mut plane = app.world_mut().query::<Ref<camera::CameraImagePlane>>();
            let before = plane.single(app.world()).unwrap().last_changed();
            assert_eq!(render(app), background);
            // A hidden plane alone doesn't prove the publication wasn't cached.
            assert_eq!(plane.single(app.world()).unwrap().last_changed(), before);
            app.world_mut().resource_mut::<ViewerData>().localization = Some(Isometry3::identity());
        }
        let pixel = render(app);
        assert_eq!(
            camera::image_error(app.world_mut()).is_some(),
            color.is_none()
        );
        let Some(color) = color else {
            assert_eq!(pixel, background, "malformed frame left a stale image");
            continue;
        };
        // At 50% opacity we should still see the blue background through the image.
        assert!(pixel[2] > 40, "image must remain transparent: {pixel:?}");
        for (actual, expected) in pixel.into_iter().zip(color).take(2) {
            assert!(
                if expected == 0 {
                    actual < 30
                } else {
                    actual > 40
                },
                "frame {id}: {pixel:?}"
            );
        }
    }
}
