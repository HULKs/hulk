pub mod ball;
pub mod command_vectors;
mod crowd;
pub(crate) mod display;
pub mod field;
pub mod goal;
mod led;
mod mesh;
mod net;
pub mod object;
pub mod robot;
pub mod stadium;
pub mod turf;
pub mod visual;

use bevy::{
    light::{DirectionalLightShadowMap, ShadowFilteringMethod},
    prelude::*,
};

use crate::bevy_mujoco::{MujocoModelUpdateSet, MujocoPoseUpdateSet};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    clap::ValueEnum,
)]
pub enum Quality {
    #[default]
    Full,
    Reduced,
}

#[derive(
    Resource, Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, clap::Args,
)]
#[serde(default)]
pub struct Graphics {
    /// Rendering quality for the Bevy window.
    #[arg(long = "graphics", value_enum, default_value_t)]
    pub quality: Quality,
    /// Show the stadium and sky around the field.
    #[arg(long, value_name = "BOOL", action = clap::ArgAction::Set, default_value_t = Self::default().stadium)]
    pub stadium: bool,
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            quality: Quality::default(),
            stadium: true,
        }
    }
}

#[derive(Component)]
enum StadiumPart {
    Scenery,
    ExtraFans,
}

fn apply_graphics(
    graphics: Res<Graphics>,
    mut shadow_map: ResMut<DirectionalLightShadowMap>,
    mut shadow_filters: Query<&mut ShadowFilteringMethod>,
    mut stadium: Query<(&StadiumPart, &mut Visibility)>,
) {
    let (size, filter) = match graphics.quality {
        Quality::Full => (4096, ShadowFilteringMethod::Gaussian),
        Quality::Reduced => (2048, ShadowFilteringMethod::Hardware2x2),
    };
    if shadow_map.size != size {
        shadow_map.size = size;
    }
    for mut current in &mut shadow_filters {
        current.set_if_neq(filter);
    }
    for (part, mut visibility) in &mut stadium {
        let show = match part {
            StadiumPart::Scenery => graphics.stadium,
            StadiumPart::ExtraFans => graphics.stadium && graphics.quality == Quality::Full,
        };
        visibility.set_if_neq(if show {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

pub struct ObjectsPlugin;

impl Plugin for ObjectsPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(command_vectors::CommandVectorsPlugin)
            .init_resource::<Graphics>()
            .init_resource::<ball::SpawnedBalls>()
            .add_observer(ball::record_spawn)
            .add_observer(ball::record_removal)
            .add_systems(
                PreUpdate,
                ball::update_physics
                    .run_if(resource_exists::<crate::team::Team>)
                    .before(MujocoModelUpdateSet),
            )
            .add_systems(
                Update,
                (
                    apply_graphics.run_if(resource_changed::<Graphics>),
                    object::cleanup_parts,
                    robot::drive_ankles.after(MujocoPoseUpdateSet),
                ),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_graphics_preserves_the_field_and_restores_the_scenery() {
        let mut app = App::new();
        app.init_resource::<DirectionalLightShadowMap>()
            .add_systems(Update, apply_graphics);
        let scenery = app
            .world_mut()
            .spawn((StadiumPart::Scenery, Visibility::Inherited))
            .id();
        let fans = app
            .world_mut()
            .spawn((StadiumPart::ExtraFans, Visibility::Inherited))
            .id();
        let field = app.world_mut().spawn(Visibility::Inherited).id();
        use Visibility::{Hidden, Inherited};
        for (quality, stadium, backdrop, crowd, shadow_size) in [
            (Quality::Full, false, Hidden, Hidden, 4096),
            (Quality::Reduced, false, Hidden, Hidden, 2048),
            (Quality::Reduced, true, Inherited, Hidden, 2048),
            (Quality::Full, true, Inherited, Inherited, 4096),
        ] {
            app.insert_resource(Graphics { quality, stadium });
            app.update();
            assert_eq!(
                app.world().resource::<DirectionalLightShadowMap>().size,
                shadow_size
            );
            assert_eq!(app.world().get::<Visibility>(scenery), Some(&backdrop));
            assert_eq!(app.world().get::<Visibility>(fans), Some(&crowd));
            assert_eq!(
                app.world().get::<Visibility>(field),
                Some(&Visibility::Inherited)
            );
        }
    }
}
