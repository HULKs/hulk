use bevy::{
    asset::RenderAssetUsages,
    gltf::gltf,
    image::{CompressedImageFormats, ImageSampler, ImageSamplerDescriptor, ImageType},
    prelude::*,
    render::render_resource::TextureFormat,
};
use color_eyre::eyre::ContextCompat;
use mujoco_rs::prelude::{MjSpec, MjtGeomBase, MjtJoint, SpecItem};

use super::{
    mesh::{MeshParts, read_glb},
    visual::ObjectVisualAssets,
};
use crate::{
    bevy_mujoco::{MjcfObject, MujocoBody},
    parameters::BallParameters,
    robotics::Robotics,
};

/// The match ball of the 2026 World Cup. The README names its author and license.
const MODEL: &str = "trionda.glb";

#[derive(Component)]
pub struct Ball;

/// Live balls in insertion order, independent of entity index reuse.
#[derive(Default, Resource)]
pub struct SpawnedBalls(pub Vec<Entity>);

pub fn record_spawn(event: On<Add<Ball>>, mut balls: ResMut<SpawnedBalls>) {
    balls.0.push(event.entity);
}

pub fn record_removal(event: On<Remove<Ball>>, mut balls: ResMut<SpawnedBalls>) {
    balls.0.retain(|entity| *entity != event.entity);
}

pub struct BallAssets {
    mesh: Handle<Mesh>,
    solid: Handle<StandardMaterial>,
    radius: f32,
    parameters: BallParameters,
}

/// The ball with a radius of one meter.
pub(super) struct Model {
    mesh: Mesh,
    color: Image,
    normals: Image,
}

pub(super) fn load_model(paths: &crate::Paths) -> color_eyre::Result<Model> {
    let (document, blob) = read_glb(&paths.asset(MODEL))?;
    let primitive = document
        .meshes()
        .flat_map(|mesh| mesh.primitives())
        .next()
        .wrap_err("the ball has no mesh")?;
    let reader = primitive.reader(|_| Some(&blob));
    let mut parts = MeshParts::default();
    parts.read(&primitive, &blob)?;
    let uvs = reader.read_tex_coords(0).wrap_err("missing UVs")?;
    parts.uvs = uvs.into_f32().map(Vec2::from).collect();
    let tangents = reader.read_tangents().wrap_err("missing tangents")?;
    let mut mesh = parts
        .finish()
        .with_inserted_attribute(Mesh::ATTRIBUTE_TANGENT, tangents.collect::<Vec<_>>())
        .scaled_by(Vec3::splat(1.0 / primitive.bounding_box().max[0]));
    // Picking needs the shape on the CPU.
    mesh.asset_usage = RenderAssetUsages::default();

    let material = primitive.material();
    let color = material.pbr_metallic_roughness().base_color_texture();
    let normals = material.normal_texture();
    Ok(Model {
        mesh,
        color: read_texture(color.wrap_err("missing color")?.texture(), &blob, true)?,
        normals: read_texture(normals.wrap_err("missing normals")?.texture(), &blob, false)?,
    })
}

/// Decode a texture and add smaller versions of it, so that a distant ball does not flicker.
fn read_texture(texture: gltf::Texture, blob: &[u8], srgb: bool) -> color_eyre::Result<Image> {
    let gltf::image::Source::View { view, mime_type } = texture.source().source() else {
        color_eyre::eyre::bail!("the ball's textures are not embedded");
    };
    let mut image = Image::from_buffer(
        &blob[view.offset()..view.offset() + view.length()],
        ImageType::MimeType(mime_type),
        CompressedImageFormats::NONE,
        true,
        ImageSampler::Descriptor(ImageSamplerDescriptor {
            anisotropy_clamp: 16,
            ..ImageSamplerDescriptor::linear()
        }),
        RenderAssetUsages::RENDER_WORLD,
    )?;
    let mut level = image.clone().try_into_dynamic()?;
    let data = image.data.as_mut().wrap_err("the texture is empty")?;
    while level.width().min(level.height()) > 1 {
        level = level.thumbnail_exact(level.width() / 2, level.height() / 2);
        data.extend(level.to_rgba8().into_raw());
        image.texture_descriptor.mip_level_count += 1;
    }
    if !srgb {
        image.texture_descriptor.format = TextureFormat::Rgba8Unorm;
    }
    Ok(image)
}

impl BallAssets {
    pub(super) fn load(world: &mut World, model: Model) -> Self {
        let robot = world.resource::<Robotics>();
        let radius = robot.field_dimensions.ball_radius;
        let parameters = robot.parameters.snapshot().typed().ball.clone();
        let mut images = world.resource_mut::<Assets<Image>>();
        let base_color_texture = images.add(model.color);
        let normal_map_texture = images.add(model.normals);
        let mesh = model.mesh.scaled_by(Vec3::splat(radius));
        let mesh = world.resource_mut::<Assets<Mesh>>().add(mesh);
        let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
        Self {
            mesh,
            solid: materials.add(StandardMaterial {
                base_color_texture: Some(base_color_texture),
                normal_map_texture: Some(normal_map_texture),
                perceptual_roughness: 0.45,
                ..default()
            }),
            radius,
            parameters,
        }
    }

    fn mjcf_object(&self) -> MjcfObject {
        mjcf_object(self.radius.into(), self.parameters.clone())
    }
}

pub fn spawn(commands: &mut Commands, assets: &BallAssets, transform: Transform) -> Entity {
    let mut ball = commands.spawn_empty();
    let entity = ball.id();
    ball.insert((
        Ball,
        assets.mjcf_object(),
        MujocoBody::new(entity, "ball"),
        Mesh3d(assets.mesh.clone()),
        MeshMaterial3d(assets.solid.clone()),
        transform,
    ));
    entity
}

// The field and ball size are fixed for the session. Only contact and joint
// parameters can change while the scene is active.
pub fn update_physics(
    robot: Res<Robotics>,
    mut assets: ResMut<ObjectVisualAssets>,
    mut balls: Query<&mut MjcfObject, With<Ball>>,
) {
    let parameters = robot.parameters.snapshot();
    let ball = &parameters.typed().ball;
    if assets.ball.parameters == *ball {
        return;
    }
    assets.ball.parameters = ball.clone();
    for mut object in &mut balls {
        *object = assets.ball.mjcf_object();
    }
}

pub(crate) fn mjcf_object(radius: f64, parameters: BallParameters) -> MjcfObject {
    MjcfObject::from_factory(move || ball_spec(radius, &parameters), "ball")
        .with_free_joint("ball_free_joint")
        .grounded()
}

pub(crate) fn ball_spec(radius: f64, parameters: &BallParameters) -> Result<MjSpec, String> {
    let mut spec = MjSpec::new();
    let body = spec.world_body_mut().add_body();
    body.set_name("ball").map_err(|error| error.to_string())?;

    let joint = body.add_joint();
    joint
        .set_name("ball_free_joint")
        .map_err(|error| error.to_string())?;
    joint
        .with_type(MjtJoint::mjJNT_FREE)
        .with_damping([parameters.joint_damping as f64, 0.0, 0.0])
        .with_frictionloss(parameters.joint_friction_loss as f64);

    let geom = body.add_geom();
    geom.set_name("ball").map_err(|error| error.to_string())?;
    geom.with_type(MjtGeomBase::mjGEOM_SPHERE)
        .with_size([radius, 0.0, 0.0])
        .with_mass(parameters.mass as f64)
        .with_friction(parameters.friction.map(f64::from))
        .with_solref(parameters.solref.map(f64::from))
        .with_solimp(parameters.solimp.map(f64::from))
        .with_priority(1)
        .with_condim(6)
        .with_conaffinity(1 | super::goal::NET_COLLISION);

    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ball_is_round_and_its_textures_have_every_size() {
        let model = load_model(&crate::Paths::test()).unwrap();
        let positions = model.mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap();
        for position in positions.as_float3().unwrap() {
            assert!((Vec3::from(*position).length() - 1.0).abs() < 0.03);
        }
        for image in [&model.color, &model.normals] {
            let levels = image.texture_descriptor.mip_level_count;
            assert_eq!(levels, image.width().ilog2() + 1);
            let texels: u32 = (0..levels)
                .map(|level| (image.width() >> level).pow(2))
                .sum();
            assert_eq!(image.data.as_ref().unwrap().len() as u32, texels * 4);
        }
    }
}
