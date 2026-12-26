use bevy::prelude::*;

use super::{ball::BallAssets, goal::GoalAssets, robot::RobotAssets};

#[derive(Resource)]
pub struct ObjectVisualAssets {
    pub ball: BallAssets,
    pub goal: GoalAssets,
    pub robot: RobotAssets,
    pub grass: Handle<Image>,
}

/// Prepare scene assets on the startup thread before creating any robot sessions.
pub(crate) struct PreparedAssets {
    robot: super::robot::Model,
    ball: super::ball::Model,
    fans: super::crowd::Fans,
    grass: Image,
}

impl PreparedAssets {
    pub fn load(paths: &crate::Paths) -> color_eyre::Result<Self> {
        Ok(Self {
            robot: super::robot::load_model(paths)?,
            ball: super::ball::load_model(paths)?,
            fans: super::crowd::Fans::load(paths)?,
            grass: super::turf::grass_texture(),
        })
    }

    pub fn install(self, world: &mut World) {
        let assets = ObjectVisualAssets {
            ball: BallAssets::load(world, self.ball),
            goal: GoalAssets::load(world),
            robot: RobotAssets::load(world, self.robot),
            grass: world.resource_mut::<Assets<Image>>().add(self.grass),
        };
        world.insert_resource(assets);
        world.insert_resource(self.fans);
    }
}

/// Release the match assets when returning to setup.
pub(crate) fn clear(world: &mut World) {
    world.remove_resource::<ObjectVisualAssets>();
    world.remove_resource::<super::crowd::Fans>();
    world.remove_resource::<super::stadium::Scoreboard>();
    world.remove_resource::<super::turf::Lawn>();
}
