//! The crowd: low-poly fans from Blender in team colors, merged into the mesh of their stand.
use bevy::{
    asset::embedded_asset,
    pbr::{ExtendedMaterial, MaterialExtension},
    prelude::*,
    render::render_resource::AsBindGroup,
    shader::ShaderRef,
};
use color_eyre::eyre::ContextCompat;

use super::{
    mesh::{MeshParts, read_glb},
    stadium::Builder,
};
use crate::team::Team;

/// Built by `uv run fans` in tools/models.
const MODEL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/fans.glb");

/// Animates the spectators and cuts away the roof where it is seen from outside.
#[derive(Asset, AsBindGroup, TypePath, Clone)]
pub(super) struct Crowd {
    /// How much the fans of the HULKs and of the opponents celebrate, from 1 down to 0.
    #[uniform(100)]
    pub cheer: Vec4,
    /// Half extents and corner radius of the space that the stands enclose.
    #[uniform(100)]
    pub bowl: Vec4,
}
pub(super) type StandMaterial = ExtendedMaterial<StandardMaterial, Crowd>;

impl MaterialExtension for Crowd {
    fn vertex_shader() -> ShaderRef {
        "embedded://simulator/scene/crowd.wesl".into()
    }
    fn fragment_shader() -> ShaderRef {
        Self::vertex_shader()
    }
}

pub(super) struct CrowdPlugin;

impl Plugin for CrowdPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "crowd.wesl");
        app.add_plugins(MaterialPlugin::<StandMaterial>::default())
            .add_systems(Update, cheer.run_if(resource_exists::<crate::team::Team>));
    }
}

/// The fans of a team jump for a few seconds after its goal.
fn cheer(
    mut materials: ResMut<Assets<StandMaterial>>,
    mut score: Local<[u8; 2]>,
    mut joy: Local<Vec2>,
    team: Res<Team>,
    time: Res<Time>,
) {
    let Some(referee) = team.referee() else {
        return;
    };
    let now = referee.score();
    let before = std::mem::replace(&mut *score, now);
    let faded = (*joy - time.delta_secs() / 7.0).max(Vec2::ZERO);
    let new = Vec2::from_array([0, 1].map(|i| if now[i] > before[i] { 1.0 } else { faded[i] }));
    if new != *joy {
        *joy = new;
        for (_, material) in materials.iter_mut() {
            material.extension.cheer = joy.extend(0.0).extend(0.0);
        }
    }
}

/// The garments of each pose to fill the stands with: sitting, clapping, cheering and holding
/// up a scarf.
#[derive(Resource)]
pub(super) struct Fans([Vec<(String, MeshParts)>; 4]);

impl Fans {
    pub fn load() -> color_eyre::Result<Self> {
        let (document, blob) = read_glb(MODEL)?;
        let mut poses = [const { Vec::new() }; 4];
        for (pose, name) in poses.iter_mut().zip(["Sit", "Stand", "Cheer", "Scarf"]) {
            let mesh = document
                .meshes()
                .find(|mesh| mesh.name() == Some(name))
                .wrap_err_with(|| format!("the model has no {name}"))?;
            for primitive in mesh.primitives() {
                let mut part = MeshParts::default();
                part.read(&primitive, &blob)?;
                let garment = primitive.material().name().unwrap_or_default().to_owned();
                pose.push((garment, part));
            }
        }
        Ok(Self(poses))
    }

    /// Put someone on a seat, or leave it empty. `along` is -1 behind the HULKs' goal and 1
    /// behind the opponents'; most fans sit on their team's side.
    pub fn seat(
        &self,
        builder: &mut Builder,
        seat: Transform,
        along: f32,
        shade: f32,
        random: &mut Random,
    ) {
        if random.next() < 0.08 {
            return;
        }
        let hulks = along + (random.next() - 0.5) * 0.9 < 0.0;
        let neutral = random.next() < 0.2;
        let (jerseys, scarf) = match (neutral, hulks) {
            (true, _) => ([0xb0aaa0, 0x424854, 0x706458, 0x4a5a50, 0xa07c46], 0xc8c4ba),
            (false, true) => ([0x2258b2, 0x1c4696, 0x3a74c8, 0xced2d8, 0x242c3e], 0xd6deea),
            (false, false) => ([0xb0322e, 0x92282a, 0xbe4a3e, 0xcec8c4, 0x302a2e], 0xe8d6ce),
        };
        let jersey = random.pick(jerseys);
        let skin = random.pick([0xd6a68a, 0xbc8a6c, 0x8e624a, 0x624436]);
        let hair = random.pick([0x2c221e, 0x4e3828, 0x927048, 0x1c1c20, 0x807c78]);
        let trousers = random.pick([0x2c3448, 0x26262a, 0x544e46]);
        let pose = match random.next() {
            ..0.66 => 0,
            ..0.80 => 1,
            ..0.93 => 2,
            _ => 3,
        };
        let allegiance = if neutral { 2.0 } else { f32::from(!hulks) };
        let tag = Vec2::new(allegiance, random.next());
        let place = seat
            * Transform::from_rotation(Quat::from_rotation_y((random.next() - 0.5) * 0.5))
                .with_scale(Vec3::splat(0.92 + 0.14 * random.next()));
        for (garment, part) in &self.0[pose] {
            let color = match garment.as_str() {
                "Jersey" => jersey,
                "Skin" => skin,
                "Hair" => hair,
                "Scarf" => scarf,
                _ => trousers,
            };
            let [_, r, g, b] = u32::to_be_bytes(color);
            let color = Color::srgb_u8(r, g, b).to_linear() * shade;
            let mesh = &mut builder.mesh;
            mesh.triangles(part.indices.iter().copied());
            for (position, normal) in part.positions.iter().zip(&part.normals) {
                // Legs disappear in the dark between the rows.
                let color = color * (0.35 + 0.65 * (position.y / 0.9).min(1.0));
                mesh.positions.push(place.transform_point(*position));
                mesh.normals.push(place.rotation * *normal);
                mesh.colors.push(color.to_vec4());
                mesh.uvs.push(tag);
            }
        }
    }
}

/// Repeatable variety (xorshift).
pub(super) struct Random(pub u32);

impl Random {
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1 << 24) as f32
    }

    fn pick<const N: usize>(&mut self, colors: [u32; N]) -> u32 {
        colors[(self.next() * N as f32) as usize]
    }
}
