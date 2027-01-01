//! Keep text and controls at window resolution when the 3D camera changes scale.
use bevy::{
    asset::{embedded_asset, load_internal_asset},
    camera::{CompositingSpace, RenderTarget, visibility::RenderLayers},
    prelude::*,
    render::{
        Render, RenderApp, RenderSystems,
        erased_render_asset::prepare_erased_assets,
        render_asset::prepare_assets,
        render_resource::{AsBindGroup, PipelineCache, SpecializedRenderPipelines, TextureFormat},
        texture::GpuImage,
    },
    shader::{Shader, ShaderRef},
    sprite_render::{Material2d, Material2dPlugin},
};
use bevy_egui::{
    EguiContext, EguiPlugin, PrimaryEguiContext,
    render::{
        EguiPipeline, EguiPipelineKey,
        systems::{EguiPipelines, queue_pipelines_system},
    },
};

use super::stadium;
use crate::{Graphics, MatchStart, scene::Quality, theme};

pub(crate) struct DisplayPlugin;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SystemSet)]
struct SceneImageReady;

impl Plugin for DisplayPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "display.wesl");
        app.add_plugins((
            EguiPlugin {
                bindless_mode_array_size: None,
            },
            Material2dPlugin::<Scene>::default(),
        ));
        // The default egui shader decodes its premultiplied colours for linear blending.
        // Our UI camera composites in sRGB, matching egui's native colour space.
        load_internal_asset!(
            app,
            bevy_egui::render::EGUI_SHADER_HANDLE,
            "overlay.wesl",
            Shader::from_wesl
        );
        // A new image and its material arrive in the same frame during resize.
        app.sub_app_mut(RenderApp)
            .configure_sets(
                Render,
                SceneImageReady
                    .after(prepare_assets::<GpuImage>)
                    .before(prepare_erased_assets::<MeshMaterial2d<Scene>>),
            )
            .add_systems(
                Render,
                overlay_pipeline
                    .after(queue_pipelines_system)
                    .in_set(RenderSystems::Queue),
            );
        app.add_systems(Startup, overlay_camera)
            .add_systems(MatchStart, scene_target)
            .add_systems(
                Update,
                target_size
                    .pipe(resize)
                    .run_if(resource_exists::<crate::team::Team>),
            );
    }
}

// bevy_egui assumes a linear compositing pass for SDR. Our single egui view
// uses Bevy's gamma compositing target, which stores the channel values directly.
fn overlay_pipeline(
    cache: Res<PipelineCache>,
    pipeline: Res<EguiPipeline>,
    mut variants: ResMut<SpecializedRenderPipelines<EguiPipeline>>,
    mut views: ResMut<EguiPipelines>,
) {
    for id in views.0.values_mut() {
        *id = variants.specialize(
            &cache,
            &pipeline,
            EguiPipelineKey {
                target_format: TextureFormat::Rgba8Unorm,
            },
        );
    }
}

fn overlay_camera(mut commands: Commands) {
    let mut context = EguiContext::default();
    theme::install(context.get_mut());
    commands.spawn((
        Camera2d,
        context,
        PrimaryEguiContext,
        CompositingSpace::Srgb,
        RenderLayers::layer(1),
        Camera {
            order: 1,
            ..default()
        },
    ));
}

#[derive(Asset, AsBindGroup, TypePath, Clone)]
struct Scene {
    #[texture(0)]
    #[sampler(1)]
    image: Handle<Image>,
}

impl Material2d for Scene {
    fn fragment_shader() -> ShaderRef {
        "embedded://simulator/scene/display.wesl".into()
    }
}

fn scene_target(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Scene>>,
    mut meshes: ResMut<Assets<Mesh>>,
) {
    commands.spawn((Camera3d::default(), stadium::camera_look(&mut images)));
    commands.spawn((
        Mesh2d(meshes.add(Rectangle::default())),
        MeshMaterial2d(materials.add(Scene { image: default() })),
        RenderLayers::layer(1),
    ));
}

fn target_size(window: Single<&Window>, graphics: Res<Graphics>) -> UVec2 {
    let pixels = window.physical_size();
    let size = match graphics.quality {
        Quality::Full => pixels,
        Quality::Reduced => {
            let scale = (1.2 / window.scale_factor()).min(0.75);
            (pixels.as_vec2() * scale).round().as_uvec2()
        }
    };
    size.max(UVec2::ONE)
}

fn resize(
    In(size): In<UVec2>,
    window: Single<&Window>,
    mut camera: Single<(&mut RenderTarget, &mut Projection), With<Camera3d>>,
    mut screen: Single<(&mut Transform, &MeshMaterial2d<Scene>)>,
    mut materials: ResMut<Assets<Scene>>,
    mut images: ResMut<Assets<Image>>,
) {
    screen
        .0
        .set_if_neq(Transform::from_scale(window.size().extend(1.0)));
    if camera
        .0
        .as_image()
        .and_then(|image| images.get(image))
        .is_some_and(|image| image.size() == size)
    {
        return;
    }
    // A resized image gets a new GPU texture view. Rebind the camera and the
    // material together so the screen cannot keep sampling the old view.
    let image = images.add(Image::new_target_texture(
        size.x,
        size.y,
        TextureFormat::Rgba8UnormSrgb,
        None,
    ));
    *camera.0 = image.clone().into();
    // Bevy updates projection before the new image's asset event arrives.
    camera.1.set_changed();
    materials.get_mut(&screen.1.0).unwrap().image = image;
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    #[test]
    fn size_changes_rebind_both_ends_of_the_scene_texture() {
        let mut world = World::new();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Assets<Scene>>();
        world.spawn(Window::default());
        let camera = world.spawn(Camera3d::default()).id();
        let scene = world
            .resource_mut::<Assets<Scene>>()
            .add(Scene { image: default() });
        world.spawn((Transform::default(), MeshMaterial2d(scene.clone())));

        let mut render = |size| {
            world.run_system_once_with(resize, size).unwrap();
            let target = world
                .get::<RenderTarget>(camera)
                .unwrap()
                .as_image()
                .unwrap();
            assert_eq!(
                target,
                &world.resource::<Assets<Scene>>().get(&scene).unwrap().image
            );
            assert_eq!(
                world
                    .resource::<Assets<Image>>()
                    .get(target)
                    .unwrap()
                    .size(),
                size
            );
            target.id()
        };
        let full = UVec2::new(1280, 800);
        let first = render(full);
        assert_eq!(render(full), first);
        let reduced = render(UVec2::new(960, 600));
        assert_ne!(reduced, first);
        assert_ne!(render(full), reduced);
    }
}
